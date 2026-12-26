//! 内部API直接呼び出しモードでのベンチマーク実行

use crate::nnue_routing::{
    NativeRouting, ProgressCoefficients, parse_native_layer_stack_bucket_mode,
};
use std::sync::mpsc;
use std::thread;

use anyhow::{Context, Result};

use rshogi_core::eval::{MaterialLevel, set_eval_hash_enabled, set_material_level};
#[cfg(feature = "diagnostics")]
use rshogi_core::eval::{eval_hash_stats, reset_eval_hash_stats};
use rshogi_core::nnue::{get_network, init_nnue};
use rshogi_core::position::Position;
use rshogi_core::search::{LimitsType, Search, SearchInfo};

use crate::config::{BenchmarkConfig, LimitType};
use crate::positions::load_positions;
use crate::report::{BenchResult, BenchmarkReport, EvalInfo, ThreadResult};
use crate::system::collect_system_info;
use crate::utils::SEARCH_STACK_SIZE;

/// 内部API直接呼び出しモードでベンチマークを実行
pub fn run_internal_benchmark(config: &BenchmarkConfig) -> Result<BenchmarkReport> {
    // 評価関数の共通設定
    setup_eval(config)?;

    if config.reuse_search {
        run_internal_benchmark_reuse(config)
    } else {
        run_internal_benchmark_standard(config)
    }
}

/// 評価関数の初期化
fn setup_eval(config: &BenchmarkConfig) -> Result<()> {
    // usi_options から MaterialLevel を探して設定
    for opt in &config.eval_config.usi_options {
        if let Some(value) = opt.strip_prefix("MaterialLevel=")
            && let Ok(v) = value.parse::<u8>()
            && let Some(level) = MaterialLevel::from_value(v)
        {
            set_material_level(level);
            println!("MaterialLevel set to: {v}");
        }
    }

    // EvalHash設定
    set_eval_hash_enabled(config.use_eval_hash);
    println!(
        "EvalHash: {} (size: {}MB)",
        if config.use_eval_hash {
            "enabled"
        } else {
            "disabled"
        },
        config.eval_hash_mb
    );

    // NNUE初期化（指定時のみ）
    if let Some(nnue_path) = &config.eval_config.nnue_file {
        match init_nnue(nnue_path) {
            Ok(()) => {
                println!("NNUE initialized from: {}", nnue_path.display());
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                println!("NNUE already initialized, skipping");
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "Failed to initialize NNUE from '{}': {e}",
                    nnue_path.display()
                ));
            }
        }
        let option_value = |name: &str| {
            config.eval_config.usi_options.iter().find_map(|option| {
                let (key, value) = option.split_once('=')?;
                key.eq_ignore_ascii_case(name).then_some(value)
            })
        };
        let mode = option_value("LS_BUCKET_MODE")
            .map(|value| {
                parse_native_layer_stack_bucket_mode(value)
                    .with_context(|| format!("invalid LS_BUCKET_MODE={value}"))
            })
            .transpose()?;
        let progress_buckets = option_value("LS_PROGRESS_BUCKETS")
            .map(|value| {
                value
                    .parse::<usize>()
                    .with_context(|| format!("invalid LS_PROGRESS_BUCKETS={value}"))
            })
            .transpose()?;
        let coeff = option_value("LS_PROGRESS_COEFF");
        let network = get_network().context("NNUE was not initialized")?;
        if let Some(plan) = NativeRouting::prepare(
            network.layer_stack_num_buckets(),
            network.layer_stack_bucket_spec(),
            mode,
            progress_buckets,
            coeff.is_some(),
        )
        .context("internal routing: LS_BUCKET_MODE / LS_PROGRESS_BUCKETS / LS_PROGRESS_COEFF")?
        {
            plan.apply(|| coeff.map(|path| ProgressCoefficients::load(path.as_ref())).transpose())?;
        }
    }
    Ok(())
}

/// 標準モードでベンチマークを実行（各局面ごとに新しいSearchを作成）
fn run_internal_benchmark_standard(config: &BenchmarkConfig) -> Result<BenchmarkReport> {
    let positions = load_positions(config)?;
    let mut all_results = Vec::new();

    for threads in &config.threads {
        println!("=== Threads: {threads} ===");

        // EvalHash 統計をリセット
        #[cfg(feature = "diagnostics")]
        reset_eval_hash_stats();

        let mut thread_results = Vec::new();
        let tt_mb = config.tt_mb;
        let num_threads = *threads;

        for iteration in 0..config.iterations {
            if config.iterations > 1 {
                println!("Iteration {}/{}", iteration + 1, config.iterations);
            }

            for (name, sfen) in &positions {
                if config.verbose {
                    println!("  Position: {name}");
                }

                // 局面設定
                let mut pos = Position::new();
                pos.set_sfen(sfen).with_context(|| format!("Invalid SFEN: {sfen}"))?;

                // 制限設定
                let mut limits = LimitsType::default();
                limits.set_start_time();

                match config.limit_type {
                    LimitType::Depth => limits.depth = config.limit as i32,
                    LimitType::Nodes => limits.nodes = config.limit,
                    LimitType::Movetime => limits.movetime = config.limit as i64,
                }

                // 探索実行（専用スタックサイズのスレッドで実行）
                let verbose = config.verbose;
                let sfen_clone = sfen.to_string();
                let eval_hash_mb = config.eval_hash_mb;
                let bench_result = thread::Builder::new()
                    .stack_size(SEARCH_STACK_SIZE)
                    .spawn(move || {
                        let mut search = Search::new(tt_mb as usize);
                        search.set_num_threads(num_threads);
                        search.resize_eval_hash(eval_hash_mb as usize);

                        let mut last_info: Option<SearchInfo> = None;
                        let result = search.go(
                            &mut pos,
                            limits,
                            Some(|info: &SearchInfo| {
                                last_info = Some(info.clone());
                                if verbose {
                                    println!("    {}", info.to_usi_string());
                                }
                            }),
                        );

                        BenchResult {
                            sfen: sfen_clone,
                            depth: result.depth,
                            nodes: result.nodes,
                            time_ms: last_info.as_ref().map(|i| i.time_ms).unwrap_or(0),
                            nps: last_info.as_ref().map(|i| i.nps).unwrap_or(0),
                            hashfull: last_info.as_ref().map(|i| i.hashfull).unwrap_or(0),
                            bestmove: result.best_move.to_usi(),
                            is_warmup: None,
                            search_run_index: None,
                        }
                    })
                    .with_context(|| "Failed to spawn search thread")?
                    .join()
                    .map_err(|e| {
                        let panic_msg = if let Some(s) = e.downcast_ref::<&str>() {
                            s.to_string()
                        } else if let Some(s) = e.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "Unknown panic".to_string()
                        };
                        anyhow::anyhow!("Search thread panicked: {panic_msg}")
                    })?;

                if config.verbose {
                    println!(
                        "    depth={} nodes={} time={}ms nps={}",
                        bench_result.depth,
                        bench_result.nodes,
                        bench_result.time_ms,
                        bench_result.nps
                    );
                }

                thread_results.push(bench_result);
            }
        }

        // EvalHash 統計を表示
        #[cfg(feature = "diagnostics")]
        if config.use_eval_hash {
            let stats = eval_hash_stats();
            println!("EvalHash stats: {stats}");
        }

        all_results.push(ThreadResult {
            threads: *threads,
            results: thread_results,
        });
    }

    Ok(BenchmarkReport {
        system_info: collect_system_info(),
        engine_name: Some("internal".to_string()),
        engine_path: None,
        eval_info: Some(EvalInfo::from(&config.eval_config)),
        results: all_results,
    })
}

/// Search再利用モードでベンチマークを実行（履歴統計の蓄積効果を測定）
fn run_internal_benchmark_reuse(config: &BenchmarkConfig) -> Result<BenchmarkReport> {
    let positions = load_positions(config)?;
    let mut all_results = Vec::new();

    for threads in &config.threads {
        println!("=== Threads: {threads} (reuse_search mode) ===");

        // EvalHash 統計をリセット
        #[cfg(feature = "diagnostics")]
        reset_eval_hash_stats();

        // 設定値をキャプチャ
        let tt_mb = config.tt_mb;
        let num_threads = *threads;
        let positions_clone = positions.clone();
        let iterations = config.iterations;
        let warmup = config.warmup;
        let verbose = config.verbose;
        let limit_type = config.limit_type;
        let limit = config.limit;
        let eval_hash_mb = config.eval_hash_mb;

        // チャネルで結果を受け取る
        let (tx, rx) = mpsc::channel::<BenchResult>();

        // 専用ワーカースレッドで全局面を探索
        let handle = thread::Builder::new()
            .stack_size(SEARCH_STACK_SIZE)
            .spawn(move || {
                // Searchインスタンスを1回だけ作成
                let mut search = Search::new(tt_mb as usize);
                search.set_num_threads(num_threads);
                search.resize_eval_hash(eval_hash_mb as usize);
                let mut search_run_index: u32 = 0;

                // ウォームアップフェーズ
                for warmup_iter in 0..warmup {
                    if verbose {
                        println!("Warmup {}/{}", warmup_iter + 1, warmup);
                    }
                    for (name, sfen) in &positions_clone {
                        if verbose {
                            println!("  Position: {name} (warmup)");
                        }
                        let result = run_single_search(
                            &mut search,
                            sfen,
                            limit_type,
                            limit,
                            verbose,
                            true,
                            search_run_index,
                        );
                        let _ = tx.send(result);
                        search_run_index += 1;
                    }
                }

                // 本番フェーズ
                for iteration in 0..iterations {
                    if iterations > 1 {
                        println!("Iteration {}/{}", iteration + 1, iterations);
                    }
                    for (name, sfen) in &positions_clone {
                        if verbose {
                            println!("  Position: {name}");
                        }
                        let result = run_single_search(
                            &mut search,
                            sfen,
                            limit_type,
                            limit,
                            verbose,
                            false,
                            search_run_index,
                        );
                        if verbose {
                            println!(
                                "    depth={} nodes={} time={}ms nps={}",
                                result.depth, result.nodes, result.time_ms, result.nps
                            );
                        }
                        let _ = tx.send(result);
                        search_run_index += 1;
                    }
                }
            })
            .with_context(|| "Failed to spawn worker thread")?;

        // スレッド終了を待機（tx はスレッド内でスコープ終了時にドロップされる）
        handle.join().map_err(|_| anyhow::anyhow!("Worker thread panicked"))?;

        // 結果を収集（スレッド終了後、チャネルは自動的にクローズされている）
        let thread_results: Vec<BenchResult> = rx.into_iter().collect();

        // EvalHash 統計を表示
        #[cfg(feature = "diagnostics")]
        if config.use_eval_hash {
            let stats = eval_hash_stats();
            println!("EvalHash stats: {stats}");
        }

        all_results.push(ThreadResult {
            threads: *threads,
            results: thread_results,
        });
    }

    Ok(BenchmarkReport {
        system_info: collect_system_info(),
        engine_name: Some("internal (reuse_search)".to_string()),
        engine_path: None,
        eval_info: Some(EvalInfo::from(&config.eval_config)),
        results: all_results,
    })
}

/// 単一局面の探索を実行（ヘルパー関数）
fn run_single_search(
    search: &mut Search,
    sfen: &str,
    limit_type: LimitType,
    limit: u64,
    verbose: bool,
    is_warmup: bool,
    search_run_index: u32,
) -> BenchResult {
    let mut pos = Position::new();
    if let Err(e) = pos.set_sfen(sfen) {
        eprintln!("Error setting SFEN: {e}");
        return BenchResult {
            sfen: sfen.to_string(),
            depth: 0,
            nodes: 0,
            time_ms: 0,
            nps: 0,
            hashfull: 0,
            bestmove: "none".to_string(),
            is_warmup: Some(is_warmup),
            search_run_index: Some(search_run_index),
        };
    }

    let mut limits = LimitsType::default();
    limits.set_start_time();
    match limit_type {
        LimitType::Depth => limits.depth = limit as i32,
        LimitType::Nodes => limits.nodes = limit,
        LimitType::Movetime => limits.movetime = limit as i64,
    }

    let mut last_info: Option<SearchInfo> = None;
    let result = search.go(
        &mut pos,
        limits,
        Some(|info: &SearchInfo| {
            last_info = Some(info.clone());
            if verbose {
                println!("    {}", info.to_usi_string());
            }
        }),
    );

    BenchResult {
        sfen: sfen.to_string(),
        depth: result.depth,
        nodes: result.nodes,
        time_ms: last_info.as_ref().map(|i| i.time_ms).unwrap_or(0),
        nps: last_info.as_ref().map(|i| i.nps).unwrap_or(0),
        hashfull: last_info.as_ref().map(|i| i.hashfull).unwrap_or(0),
        bestmove: result.best_move.to_usi(),
        is_warmup: Some(is_warmup),
        search_run_index: Some(search_run_index),
    }
}
