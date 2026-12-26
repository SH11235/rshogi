//! CSA対局クライアント
//!
//! USIエンジンをCSAプロトコル対局サーバー（floodgate等）に接続し、
//! CLIからバックグラウンドで連続対局を実行する。
//!
//! # 使用例
//!
//! ```bash
//! # TOML設定ファイルから実行
//! cargo run -p rshogi-csa-client -- config.toml
//!
//! # CLIオプションでオーバーライド
//! cargo run -p rshogi-csa-client -- config.toml --id my_engine --ponder
//! ```

mod options_reload;

use options_reload::OptionsReloader;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgAction, Parser, ValueEnum};

use rshogi_csa_client::config::CsaClientConfig;
use rshogi_csa_client::engine::{SpawnOptions, UsiEngine};
use rshogi_csa_client::events::SessionOutcome;
use rshogi_csa_client::jsonl::write_game_jsonl_with_status;
use rshogi_csa_client::protocol::{CsaConnection, GameResult, compute_effective_retry_delay};
use rshogi_csa_client::record::{RecordStatus, save_record_with_status};
use rshogi_csa_client::session::{run_game_session, run_resumed_session_with_record};
use rshogi_csa_client::transport::{ConnectOpts, TransportTarget};

/// `--target` プリセット。本リポ単一 Cloudflare アカウントの staging / production
/// Worker（カスタムドメイン経由）への 1 コマンド接続を提供する。別アカウント /
/// 自前 Worker に接続する場合は `--target` を使わず TOML / `--host` で URL を直接指定する。
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum TargetPreset {
    /// staging Worker (`stg.rshogi-csa-server.sh11235.com`)。
    /// allowlist (`WS_ALLOWED_ORIGINS`) に登録された `https://csa-client-local` を
    /// `Origin` として送る。
    Staging,
    /// production Worker (`rshogi-csa-server.sh11235.com`)。
    /// ネイティブ経路として Origin を送らない (=`ws_origin = None`)。production の
    /// `WS_ALLOWED_ORIGINS` は非空だが、Origin 欠落リクエストは allowlist の内容に
    /// 関わらず通過する。
    Production,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum CliColor {
    Black,
    White,
}

impl CliColor {
    fn as_str(self) -> &'static str {
        match self {
            CliColor::Black => "black",
            CliColor::White => "white",
        }
    }
}

#[derive(Parser)]
#[command(
    name = "csa_client",
    about = "CSA対局クライアント — USIエンジンをCSAサーバーに接続"
)]
struct Cli {
    /// TOML設定ファイルのパス
    config: Option<PathBuf>,

    /// 接続先プリセット。`--target {staging,production}` で本リポ単一アカウントの
    /// Worker に 1 コマンドで繋がる。`--room-id` / `--handle` / `--color` を併指定する。
    #[arg(long, value_enum)]
    target: Option<TargetPreset>,

    /// `--target` 利用時の room_id。Worker は `/ws/<room_id>` でルームを区切る。
    /// 黒・白で同じ値を入れること（マッチング成立条件）。
    #[arg(long)]
    room_id: Option<String>,

    /// `--target` 利用時のログインハンドル。CSA LOGIN ID は
    /// `<handle>+<game_name>+<color>` 形式で組み立てる（Workers GameRoom 要求）。
    /// `<game_name>` は `--game-name` の値（`--target` 利用時は必須）。
    #[arg(long)]
    handle: Option<String>,

    /// `--target` 利用時の手番。
    #[arg(long, value_enum)]
    color: Option<CliColor>,

    /// LobbyDO マッチングモード。`--target` と `--handle` / `--color` 併用必須。
    /// `/ws/lobby` に接続して LOGIN_LOBBY → MATCHED 受信 → 指定された room_id へ
    /// 接続して対局するループを `--max-games` まで繰り返す。
    #[arg(long, default_value_t = false)]
    lobby: bool,

    /// LOGIN handle の `<game_name>` 部分。`--target {staging,production}` 利用時は
    /// 両 Worker が `CLOCK_PRESETS` strict mode のため**必須**で、登録済み preset 名
    /// (例: `byoyomi-msec-10-100` / `byoyomi-120-5` / `floodgate-600-10`) を指定して
    /// clock を選ぶ。`--lobby` 利用時はマッチング pool 名としても用いる
    /// (同 game_name 同士でしかマッチングしない)。`[A-Za-z0-9_-]` / 1〜32 文字制限。
    #[arg(long)]
    game_name: Option<String>,

    /// CSAサーバーホスト名
    #[arg(long)]
    host: Option<String>,

    /// CSAサーバーポート番号
    #[arg(long)]
    port: Option<u16>,

    /// ログインID
    #[arg(long)]
    id: Option<String>,

    /// パスワード
    #[arg(long)]
    password: Option<String>,

    /// USIエンジンのパス
    #[arg(long)]
    engine: Option<PathBuf>,

    /// USI_Hash サイズ (MB)
    #[arg(long)]
    hash: Option<i64>,

    /// Ponder 有効化
    #[arg(long, default_missing_value = "true", num_args = 0..=1)]
    ponder: Option<bool>,

    /// Floodgate モード
    #[arg(long, default_missing_value = "true", num_args = 0..=1)]
    floodgate: Option<bool>,

    /// WebSocket Upgrade 時の Origin ヘッダ値（`wss://` 接続時のみ意味あり）。
    /// 例: `https://csa-client.example.local`
    #[arg(long)]
    ws_origin: Option<String>,

    /// Keep-alive 間隔 (秒)
    #[arg(long)]
    keep_alive: Option<u64>,

    /// 秒読みマージン (ms)
    #[arg(long)]
    margin_msec: Option<u64>,

    /// 最大対局数 (0 = 無制限)
    #[arg(long)]
    max_games: Option<u32>,

    /// ログレベル
    #[arg(long)]
    log_level: Option<String>,

    /// 棋譜保存ディレクトリ
    #[arg(long)]
    record_dir: Option<PathBuf>,

    /// analyze_selfplay 互換 JSONL の出力先上書き（未指定時は `record.dir/jsonl/`）。
    /// 出力を止めるには TOML で `record.save_jsonl = false` を指定する。
    #[arg(long)]
    jsonl_out: Option<PathBuf>,

    /// USIエンジンオプション (K=V,K=V,...)
    #[arg(long)]
    options: Option<String>,

    /// engine stderr を csa_client log に多重化する (`log::info!("[engine stderr] ...")`).
    /// debug / 初期セットアップ用。default は false (既存の ring buffer 末尾捕捉のみ)。
    /// TOML の `engine.stderr_passthrough` でも指定可。
    ///
    /// `--engine-stderr-passthrough` / `--no-engine-stderr-passthrough` のペアで指定する。
    /// 両方指定された場合は clap の `overrides_with` により最後に指定された方が勝つ。
    /// 旧形式 `--engine-stderr-passthrough=false` は廃止 (`--no-engine-stderr-passthrough` を使用)。
    #[arg(
        long = "engine-stderr-passthrough",
        action = ArgAction::SetTrue,
        overrides_with = "no_engine_stderr_passthrough_flag"
    )]
    engine_stderr_passthrough_flag: bool,

    /// `--engine-stderr-passthrough` を打ち消す。TOML 値を CLI から明示的に false 上書きする
    /// 用途で使用する。両方指定された場合は最後に指定された方が勝つ。
    #[arg(
        long = "no-engine-stderr-passthrough",
        action = ArgAction::SetTrue,
        overrides_with = "engine_stderr_passthrough_flag"
    )]
    no_engine_stderr_passthrough_flag: bool,
}

/// `delay` が経過するか `shutdown` が立つまで待機する。`shutdown` 検出時は早期に
/// `false` を返し、呼び出し側はループを抜けるべき (= サーバ指定の長い `retry_after`
/// を honor する間に Ctrl-C しても即座に終了できる)。
///
/// 単純な `std::thread::sleep(delay)` は signal を観測できないため、`SHUTDOWN_POLL`
/// 刻みで分割 sleep して shutdown を polling する。粒度は「Ctrl-C から終了までの
/// 体感遅延」と「polling overhead」のトレードオフで 200ms 固定 (#682 follow-up)。
const SHUTDOWN_POLL: Duration = Duration::from_millis(200);

fn sleep_with_shutdown(delay: Duration, shutdown: &AtomicBool) -> bool {
    let deadline = Instant::now().checked_add(delay);
    loop {
        if shutdown.load(Ordering::SeqCst) {
            return false;
        }
        let sleep_for = match deadline {
            Some(deadline) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return true;
                }
                remaining.min(SHUTDOWN_POLL)
            }
            // overflow (例: `retry_after=u64::MAX`): deadline を計算できないので
            // shutdown が立つまで SHUTDOWN_POLL 刻みで polling し続ける。実害は
            // 低い (server が `u64::MAX` を返す事は無く、shutdown は必ずいずれ立つ)。
            None => SHUTDOWN_POLL,
        };
        std::thread::sleep(sleep_for);
    }
}

/// retry sleep の log 出力 + `sleep_with_shutdown` の組合わせを 1 か所に集約する。
/// `acquire_lobby_match` / `run_one_game` の Err arm がそれぞれ同じブロックを
/// 持つと将来の log フォーマット変更で片方の修正が漏れるため、helper 化している。
///
/// 戻り値は `sleep_with_shutdown` をそのまま転送し、`false` のとき呼び出し側は
/// 連続対局ループを抜けるべき。
fn sleep_retry(effective: Duration, backoff: Duration, shutdown: &AtomicBool) -> bool {
    if effective > backoff {
        log::warn!(
            "サーバから retry_after を受信。{}秒後にリトライ (バックオフ {}秒を上書き)...",
            effective.as_secs(),
            backoff.as_secs()
        );
    } else {
        log::info!("{}秒後にリトライ...", effective.as_secs());
    }
    sleep_with_shutdown(effective, shutdown)
}

/// CLI で `--engine-stderr-passthrough` / `--no-engine-stderr-passthrough` のいずれかが
/// 明示指定された場合のみ `Some(bool)` を返す。未指定時は `None` を返し、TOML/環境変数の
/// 値をそのまま温存する。`overrides_with` のため両方指定後に最後に勝った方の flag のみ
/// true になる前提。
fn cli_engine_stderr_passthrough(cli: &Cli) -> Option<bool> {
    match (cli.engine_stderr_passthrough_flag, cli.no_engine_stderr_passthrough_flag) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        // (false, false): 未指定 / (true, true): clap の overrides_with の挙動上ありえないが
        // 念のため None で TOML 値を温存する。
        _ => None,
    }
}

fn main() -> Result<()> {
    // tungstenite が wss を扱う際、rustls 0.23 は process-level の CryptoProvider が
    // 明示的に登録されていないと panic する。aws-lc-rs より導入が軽い `ring` を選択し、
    // 起動時に 1 度だけ install する。`set_default` は同 process で既に install されて
    // いれば `Err` を返すので無視する。
    #[cfg(feature = "websocket")]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cli = Cli::parse();

    let mut options_reloader = cli.config.as_deref().map(OptionsReloader::new).transpose()?;

    // 設定ファイル読み込み
    let mut config = if let Some(ref path) = cli.config {
        CsaClientConfig::from_file(path)
            .with_context(|| format!("設定ファイル読み込み失敗: {}", path.display()))?
    } else {
        CsaClientConfig::default()
    };

    // `--target` プリセットを TOML の上に重ねる。CLI で room_id / handle / color が
    // 揃っていれば host / id / ws_origin / floodgate を 1 引数で組み立てる。
    apply_target_preset(&mut config, &cli)?;

    // 環境変数でオーバーライド
    apply_env_overrides(&mut config);

    // CLI オプションでオーバーライド（最優先）
    apply_cli_overrides(&mut config, &cli);

    config.validate()?;

    // ログ初期化
    init_logger(&config);

    log::info!("CSA対局クライアント起動");
    log::info!(
        "サーバー: {}:{} (ID: {})",
        config.server.host,
        config.server.port,
        config.server.id
    );
    log::info!("エンジン: {}", config.engine.path.display());

    // SIGINT ハンドラ
    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_clone = shutdown.clone();
    ctrlc::set_handler(move || {
        log::info!("終了シグナル受信。待機・対局を中止して終了します...");
        shutdown_clone.store(true, Ordering::SeqCst);
    })?;

    // エンジン起動（ループ外で保持し再利用する）
    let mut engine = spawn_engine(&config)?;

    // メイン対局ループ
    let mut games_played: u32 = 0;
    let mut wins: u32 = 0;
    let mut losses: u32 = 0;
    let mut draws: u32 = 0;
    let mut retry_delay = Duration::from_secs(config.retry.initial_delay_sec);

    loop {
        if shutdown.load(Ordering::SeqCst) {
            log::info!("シャットダウン");
            break;
        }
        if config.game.max_games > 0 && games_played >= config.game.max_games {
            log::info!("最大対局数 ({}) に達しました", config.game.max_games);
            break;
        }

        if let Some(reloader) = options_reloader.as_mut() {
            match reloader.prepare(&config.engine.options, &cli) {
                Ok(Some(update)) => {
                    if !update.changed.is_empty()
                        && let Err(error) = engine.update_options(
                            &update.changed,
                            config.game.ponder,
                            Duration::from_secs(config.engine.startup_timeout_sec),
                        )
                    {
                        log::warn!(
                            "[USI] オプション更新・準備完了待ちの失敗。旧設定で再起動: {error:#}"
                        );
                        engine.quit();
                        engine = spawn_engine(&config)?;
                    } else {
                        if !update.changed.is_empty() {
                            log::info!(
                                "[USI] 設定ファイルから {} 個のオプションを更新",
                                update.changed.len()
                            );
                        }
                        config.engine.options = update.options.clone();
                        reloader.accept(update);
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    log::warn!("[USI] 設定ファイルの再読込を見送り、旧設定を維持: {error:#}")
                }
            }
        }

        // `--lobby` モードは対局直前に LobbyDO へ問い合わせて room_id を取得する。
        let lobby_room_assignment = if cli.lobby {
            match acquire_lobby_match(&config, &cli, &shutdown) {
                Ok(Some(assignment)) => Some(assignment),
                Ok(None) => break, // shutdown
                Err(e) => {
                    log::error!("ロビー接続エラー: {e}");
                    if shutdown.load(Ordering::SeqCst) {
                        break;
                    }
                    let effective = compute_effective_retry_delay(&e.to_string(), retry_delay);
                    if !sleep_retry(effective, retry_delay, &shutdown) {
                        break;
                    }
                    retry_delay =
                        (retry_delay * 2).min(Duration::from_secs(config.retry.max_delay_sec));
                    continue;
                }
            }
        } else {
            None
        };
        let game_config = if let Some(ref assignment) = lobby_room_assignment {
            config_with_lobby_assignment(&config, assignment)
        } else {
            config.clone()
        };

        match run_one_game(&game_config, &mut engine, &shutdown, games_played) {
            Ok((result, record, record_status)) => {
                // 棋譜保存
                if let Err(e) = save_record_with_status(&record, &config.record, &record_status) {
                    log::error!("棋譜保存エラー: {e}");
                }

                // analyze_selfplay 互換 JSONL（ON/OFF と出力先は RecordConfig::jsonl_dir）
                if let Some(jsonl_dir) = config.record.jsonl_dir() {
                    match write_game_jsonl_with_status(
                        &jsonl_dir,
                        &record,
                        &config,
                        &result,
                        &record_status,
                    ) {
                        Ok(path) => log::info!("[REC] JSONL 保存: {}", path.display()),
                        Err(e) => log::error!("JSONL 保存エラー: {e}"),
                    }
                }

                games_played += 1;
                match result {
                    GameResult::Win => wins += 1,
                    GameResult::Lose => losses += 1,
                    GameResult::Draw => draws += 1,
                    _ => {}
                }
                log::info!(
                    "対局 #{games_played} 結果: {:?} | 通算: {wins}勝 {losses}敗 {draws}分",
                    result
                );

                // 成功したのでリトライ間隔をリセット
                retry_delay = Duration::from_secs(config.retry.initial_delay_sec);

                // 毎局再起動が有効なら再起動
                if config.game.restart_engine_every_game {
                    engine.quit();
                    engine = spawn_engine(&config)?;
                }
            }
            Err(e) => {
                log::error!("対局エラー: {e}");
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                // エラー後はエンジンを再起動（不整合な状態の可能性）
                engine.quit();
                let effective = compute_effective_retry_delay(&e.to_string(), retry_delay);
                if !sleep_retry(effective, retry_delay, &shutdown) {
                    break;
                }
                retry_delay =
                    (retry_delay * 2).min(Duration::from_secs(config.retry.max_delay_sec));
                engine = spawn_engine(&config)?;
            }
        }
    }

    engine.quit();
    log::info!("終了。合計 {games_played} 局: {wins}勝 {losses}敗 {draws}分");
    Ok(())
}

fn spawn_engine(config: &CsaClientConfig) -> Result<UsiEngine> {
    UsiEngine::spawn(
        &config.engine.path,
        &config.engine.options,
        SpawnOptions {
            ponder: config.game.ponder,
            startup_timeout: Duration::from_secs(config.engine.startup_timeout_sec),
            stderr_passthrough: config.engine.stderr_passthrough,
        },
    )
}

/// 1回のゲームを実行する（接続〜対局〜切断）。
///
/// `games_played` は本起動セッションでの対局完了数（0 開始）。`config.server.host` /
/// `config.server.id` に `{game_seq}` placeholder が含まれていれば
/// `games_played` に置換する。Cloudflare Workers サーバは 1 DO instance =
/// 1 対局という設計のため、連続対局では room_id を毎局変える必要があり、
/// この placeholder で host URL を局ごとに分岐する運用を提供する。本家 Floodgate の
/// ように同 server を多対局に使う場合は placeholder を入れず host を固定すればよい。
fn run_one_game(
    config: &CsaClientConfig,
    engine: &mut UsiEngine,
    shutdown: &AtomicBool,
    games_played: u32,
) -> Result<(GameResult, rshogi_csa_client::record::GameRecord, RecordStatus)> {
    let game_seq_str = games_played.to_string();
    let host = config.server.host.replace("{game_seq}", &game_seq_str);
    let id = config.server.id.replace("{game_seq}", &game_seq_str);

    // サーバー接続。host に scheme (`ws://` / `wss://` / `tcp://`) があれば
    // それに従い、無ければ既存挙動どおり `host:port` の TCP。
    let target = TransportTarget::from_host_port(&host, config.server.port)?;
    let opts = ConnectOpts {
        tcp_keepalive: config.server.keepalive.tcp,
        unacked_timeout: config.server.keepalive.unacked_timeout(),
        ws_origin: config.server.ws_origin.clone(),
    };
    let mut conn = CsaConnection::connect_with_target(&target, &opts)?;
    conn.login(&id, &config.server.password)?;

    // 対局実行
    let session_result = run_game_session(&mut conn, engine, config, shutdown);

    // 中断 (= サーバ切断) でかつ Reconnect_Token を保持している場合は 1 度だけ
    // 再接続を試みる。Workers の `RECONNECT_GRACE_SECONDS` 内に到達できれば
    // 同一対局を継続できる。reconnect 試行前に元 conn は drop / logout する。
    //
    // 判定ロジック自体は `should_attempt_reconnect` pure helper に切り出して
    // unit test で pin している。token=None (production の grace=0 構成等) の
    // 場合は reconnect 試行自体を skip するため、https://github.com/SH11235/rshogi/issues/591 の
    // `LOGIN:incorrect reconnect_rejected` 経路に到達しない。
    let reconnect_request = match session_result.as_ref() {
        Ok(outcome) => should_attempt_reconnect(outcome, shutdown.load(Ordering::SeqCst))
            .map(|(game_id, token)| (game_id, token, outcome.record.clone())),
        Err(_) => None,
    };

    if let Some((game_id, token, retained_record)) = reconnect_request {
        log::warn!(
            "[CSA] サーバ切断を検出。Reconnect_Token を持つので grace 内に再接続を試みます: game_id={}",
            game_id
        );
        let _ = conn.logout();
        drop(conn);
        let credentials = ReconnectCredentials {
            id: &id,
            password: &config.server.password,
            game_id: &game_id,
            token: &token,
        };
        match attempt_reconnect(
            &target,
            &opts,
            &credentials,
            engine,
            config,
            shutdown,
            retained_record,
        ) {
            Ok((reconnect_result, reconnect_record, record_status)) => {
                log::info!("[CSA] 再接続成功: 対局を継続して終局: {:?}", reconnect_result);
                return Ok((reconnect_result, reconnect_record, record_status));
            }
            Err(e) => {
                // engine は元 disconnect 経路で `gameover("lose")` 発射済み。
                // `attempt_reconnect` 中に `engine.new_game()` が成功した後で失敗
                // するケースではエンジンが「新局面待ち」状態のまま残るが、
                // `stop_and_wait()` は探索中でない場合は no-op として通過する
                // ことを期待する (rshogi-usi 含む主要 USI engine の挙動)。
                log::warn!("[CSA] 再接続失敗: {e}。元の Interrupted 結果で終了します。");
                let _ = engine.stop_and_wait();
                return session_result
                    .map(|outcome| (outcome.result, outcome.record, RecordStatus::Complete))
                    .map_err(|e| anyhow::anyhow!("{}", e));
            }
        }
    }

    // エラー時は投了を試みる（NF2: 対局中のエラーは投了してから再接続）
    if session_result.is_err() {
        // ponder 中の場合は stop して bestmove を待ってからクリーンアップ
        let _ = engine.stop_and_wait();
        let _ = conn.send_resign();
        let _ = engine.gameover("lose");
    }

    let _ = conn.logout();
    session_result
        .map(|outcome| (outcome.result, outcome.record, RecordStatus::Complete))
        .map_err(|e| anyhow::anyhow!("{}", e))
}

/// セッション結果から再接続を試みるべきかどうかを判定する pure helper。
///
/// 戻り値の `(game_id, token)` 順は [`ReconnectCredentials`] の `game_id` /
/// `token` フィールド順と一致させる。順序を逆転させると `attempt_reconnect`
/// が不正な認証情報を server に送るので unit test で pin する。
///
/// 戻り値:
/// - `Some((game_id, token))`: reconnect を試みるべき (中断 + token あり + 非 shutdown)
/// - `None`: reconnect を skip すべき (shutdown 中 / 通常終局 / token 未配布)
///
/// production の grace=0 構成では server から `Reconnect_Token:` 拡張行が出ないため
/// `outcome.summary.reconnect_token` が常に `None` で、本関数は `None` を返し、
/// https://github.com/SH11235/rshogi/issues/591 の `LOGIN:incorrect reconnect_rejected` 経路には到達しない。
fn should_attempt_reconnect(outcome: &SessionOutcome, shutdown: bool) -> Option<(String, String)> {
    if shutdown || outcome.result != GameResult::Interrupted {
        return None;
    }
    let summary = outcome.summary.as_ref()?;
    let token = summary.reconnect_token.as_ref()?.clone();
    Some((summary.game_id.clone(), token))
}

/// 切断検出後の再接続に必要な認証情報。多引数化を避けるためまとめる。
struct ReconnectCredentials<'a> {
    id: &'a str,
    password: &'a str,
    game_id: &'a str,
    token: &'a str,
}

/// 切断検出後の自動再接続。新規 transport で接続 → `LOGIN ... reconnect:<game_id>+<token>`
/// → resume 用 Game_Summary + Reconnect_State 受信 → セッションループ継続。
fn attempt_reconnect(
    target: &TransportTarget,
    opts: &ConnectOpts,
    creds: &ReconnectCredentials<'_>,
    engine: &mut UsiEngine,
    config: &CsaClientConfig,
    shutdown: &AtomicBool,
    retained_record: rshogi_csa_client::record::GameRecord,
) -> Result<(GameResult, rshogi_csa_client::record::GameRecord, RecordStatus)> {
    let mut conn = CsaConnection::connect_with_target(target, opts)?;
    conn.login_reconnect(creds.id, creds.password, creds.game_id, creds.token)?;
    let outcome =
        run_resumed_session_with_record(&mut conn, engine, config, shutdown, retained_record)
            .map_err(|e| anyhow::anyhow!("{}", e))?;
    let _ = conn.logout();
    Ok((outcome.outcome.result, outcome.outcome.record, outcome.status))
}

/// `--lobby` モードで成立したマッチ。`run_one_game` 直前に config を差し替えるための
/// host / id 値を保持する。
struct LobbyAssignment {
    /// MATCHED で受け取った WS URL (`wss://<subdomain>/ws/<room_id>`)。
    host: String,
    /// `<handle>+<game_name>+<color>` 形式の LOGIN ID (GameRoom DO 側のフォーマット)。
    id: String,
}

/// LobbyDO に接続して 1 ペア分のマッチング結果を取得する。
///
/// shutdown 信号が立ったら `Ok(None)` を返す (呼び出し側ループを抜ける)。
fn acquire_lobby_match(
    config: &CsaClientConfig,
    cli: &Cli,
    shutdown: &AtomicBool,
) -> Result<Option<LobbyAssignment>> {
    let game_name = cli
        .game_name
        .as_deref()
        .ok_or_else(|| anyhow!("--lobby を指定する場合 --game-name <name> も指定してください"))?;
    let handle = cli
        .handle
        .as_deref()
        .ok_or_else(|| anyhow!("--lobby を指定する場合 --handle <name> も指定してください"))?;
    let color = cli.color.ok_or_else(|| {
        anyhow!("--lobby を指定する場合 --color <black|white> も指定してください")
    })?;

    // config.server.host は `apply_target_preset` で `wss://<subdomain>/ws/lobby` に
    // セットされている前提。`/ws/lobby` 以外の経路 (例: TOML 直書きの `wss://.../ws/<room>`)
    // は LobbyDO に到達しないため early reject する。
    if !config.server.host.ends_with("/ws/lobby") {
        bail!(
            "--lobby は --target staging|production 経由で設定する想定です (host={})",
            config.server.host
        );
    }

    let target = TransportTarget::from_host_port(&config.server.host, config.server.port)?;
    let opts = ConnectOpts {
        tcp_keepalive: config.server.keepalive.tcp,
        unacked_timeout: config.server.keepalive.unacked_timeout(),
        ws_origin: config.server.ws_origin.clone(),
    };
    let mut conn = CsaConnection::connect_with_target(&target, &opts)?;

    let color_str = match color {
        CliColor::Black => "black",
        CliColor::White => "white",
    };
    let login_id = format!("{handle}+{game_name}+{color_str}");
    let password = if config.server.password.is_empty() {
        PRESET_FALLBACK_PASSWORD
    } else {
        config.server.password.as_str()
    };
    let login_line = format!("LOGIN_LOBBY {login_id} {password}");
    conn.send_raw_line(&login_line)?;

    log::info!("[Lobby] LOGIN_LOBBY 送信: handle={handle} game_name={game_name} color={color_str}");

    // LOGIN_LOBBY:OK → MATCHED <room_id> <color> の順で受信。途中 shutdown が立ったら
    // logout して None を返す。
    loop {
        let line = match conn
            .recv_lobby_line_while(config.server.keepalive.ping_interval_sec, || {
                !shutdown.load(Ordering::SeqCst)
            }) {
            Ok(Some(line)) => line,
            Ok(None) => {
                let _ = conn.send_raw_line("LOGOUT_LOBBY");
                return Ok(None);
            }
            Err(e) => {
                bail!("[Lobby] 受信エラー: {e}");
            }
        };
        if let Some(rest) = line.strip_prefix("LOGIN_LOBBY:") {
            if rest.ends_with(" OK") {
                log::info!("[Lobby] LOGIN_LOBBY OK ({rest})、MATCHED 待機");
                continue;
            }
            if rest.starts_with("incorrect") {
                bail!("[Lobby] LOGIN_LOBBY 拒否: {rest}");
            }
            if rest == "expired" {
                bail!("[Lobby] queue TTL 超過 (LOGIN_LOBBY:expired)、再試行してください");
            }
        }
        if let Some(rest) = line.strip_prefix("MATCHED ") {
            // フォーマット: `MATCHED <room_id> <color>`
            let mut parts = rest.split_whitespace();
            let room_id = parts.next().unwrap_or("");
            let assigned_color = parts.next().unwrap_or("");
            if room_id.is_empty() || assigned_color.is_empty() {
                bail!("[Lobby] MATCHED 行のフォーマット不正: {line}");
            }
            // assigned_color は client 要望と一致するはず (DirectMatch は preferred 維持)。
            // 念のため検証して mismatch なら bail (将来 Random pairing 等に備えて)。
            if assigned_color != color_str {
                bail!(
                    "[Lobby] MATCHED の color が要望と一致しません: requested={color_str} got={assigned_color}"
                );
            }
            // host を `wss://<subdomain>/ws/<room_id>` に書き換える。
            let new_host = config
                .server
                .host
                .strip_suffix("/ws/lobby")
                .map(|prefix| format!("{prefix}/ws/{room_id}"))
                .ok_or_else(|| anyhow!("config.server.host から /ws/lobby を切り出せません"))?;
            let new_id = format!("{handle}+{game_name}+{color_str}");
            log::info!("[Lobby] MATCHED 受信: room_id={room_id} → host={new_host}");
            // LobbyDO 側は MATCHED 後に WS を close するので追加 logout は不要。
            return Ok(Some(LobbyAssignment {
                host: new_host,
                id: new_id,
            }));
        }
        log::debug!("[Lobby] 未知の line: {line}");
    }
}

/// MATCHED 受信後の host / id を反映した一時 config を返す。
fn config_with_lobby_assignment(
    base: &CsaClientConfig,
    assignment: &LobbyAssignment,
) -> CsaClientConfig {
    let mut new_config = base.clone();
    new_config.server.host = assignment.host.clone();
    new_config.server.id = assignment.id.clone();
    new_config
}

/// `--target` プリセット適用時に password が空のときに埋める placeholder 値。
/// Workers GameRoom 側は LOGIN password の値を検証しないため、空でなければ任意で
/// よい。TOML / `--password` で明示的に上書きできる。
const PRESET_FALLBACK_PASSWORD: &str = "anything";

/// `--target` プリセット適用。`--target` が未指定なら no-op。
///
/// 指定時は `--handle` / `--color` を併指定必須とし、`--lobby` 未指定時は
/// `--room-id` も必須。`--lobby` 指定時は room_id に `"lobby"` を仮置きして
/// `wss://<subdomain>/ws/lobby` URL を組み立てる (実際の room_id は MATCHED 受信後に
/// `acquire_lobby_match` で差し替える)。
fn apply_target_preset(config: &mut CsaClientConfig, cli: &Cli) -> Result<()> {
    let Some(target) = cli.target else {
        return Ok(());
    };
    let room_id_owned: String;
    let room_id: &str = if cli.lobby {
        "lobby"
    } else {
        room_id_owned = cli.room_id.clone().ok_or_else(|| {
            anyhow!("--target を指定する場合 --room-id <room_id> も指定してください")
        })?;
        &room_id_owned
    };
    let handle = cli
        .handle
        .as_deref()
        .ok_or_else(|| anyhow!("--target を指定する場合 --handle <name> も指定してください"))?;
    let color = cli.color.ok_or_else(|| {
        anyhow!("--target を指定する場合 --color <black|white> も指定してください")
    })?;

    let (subdomain, ws_origin) = match target {
        TargetPreset::Staging => {
            ("stg.rshogi-csa-server.sh11235.com", Some("https://csa-client-local".to_owned()))
        }
        TargetPreset::Production => ("rshogi-csa-server.sh11235.com", None),
    };
    config.server.host = format!("wss://{subdomain}/ws/{room_id}");
    // `wss://` 経路では port 値は無視されるが、TOML schema 互換のため 0 を入れておく。
    config.server.port = 0;
    // `--target {staging,production}` は両 Worker が `CLOCK_PRESETS` を非空で持つ
    // strict mode 前提なので、LOGIN id の `<game_name>` 部分には登録済み preset 名
    // (例: `byoyomi-msec-10-100` / `floodgate-600-10`) を必ず明示してもらう。
    // 省略すると非 lobby 経路は LOGIN OK 後に GameRoom 側 preset 解決で失敗し
    // Game_Summary まで進めない (lobby 経路は LOGIN 段で UnknownGameName)。
    // `CLOCK_PRESETS = "[]"` の自前 Worker に `--target` で繋ぎたい場合は
    // `--target` を使わず TOML / `--host` で URL 直指定するルートに切り替える。
    let game_name_for_id = cli
        .game_name
        .as_deref()
        .filter(|g| !g.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "--target {{staging,production}} を指定する場合は --game-name <preset> も指定してください \
                 (両 Worker は CLOCK_PRESETS strict mode のため未登録名は LOGIN/preset 解決で拒否されます)"
            )
        })?;
    config.server.id = format!("{handle}+{game_name_for_id}+{}", color.as_str());
    if config.server.password.is_empty() {
        config.server.password = PRESET_FALLBACK_PASSWORD.to_owned();
    }
    // Workers GameRoom は floodgate=true 前提の挙動（Game_Summary で Floodgate
    // 拡張を返す等）なので、preset では強制 true。TOML で `floodgate = false` を
    // 入れていても上書きされる。CLI `--floodgate=false` は後段で勝つので回避可能。
    config.server.floodgate = true;
    config.server.ws_origin = ws_origin;
    Ok(())
}

fn apply_cli_overrides(config: &mut CsaClientConfig, cli: &Cli) {
    if let Some(ref host) = cli.host {
        config.server.host = host.clone();
    }
    if let Some(port) = cli.port {
        config.server.port = port;
    }
    if let Some(ref id) = cli.id {
        config.server.id = id.clone();
    }
    if let Some(ref pw) = cli.password {
        config.server.password = pw.clone();
    }
    if let Some(ref path) = cli.engine {
        config.engine.path = path.clone();
    }
    if let Some(hash) = cli.hash {
        config.engine.options.insert("USI_Hash".to_string(), toml::Value::Integer(hash));
    }
    if let Some(ponder) = cli.ponder {
        config.game.ponder = ponder;
    }
    if let Some(fg) = cli.floodgate {
        config.server.floodgate = fg;
    }
    if let Some(ref origin) = cli.ws_origin {
        config.server.ws_origin = Some(origin.clone());
    }
    if let Some(ka) = cli.keep_alive {
        config.server.keepalive.ping_interval_sec = ka;
    }
    if let Some(margin) = cli.margin_msec {
        config.time.margin_msec = margin;
    }
    if let Some(max) = cli.max_games {
        config.game.max_games = max;
    }
    if let Some(ref level) = cli.log_level {
        config.log.level = level.clone();
    }
    if let Some(ref dir) = cli.record_dir {
        config.record.dir = dir.clone();
    }
    if let Some(ref dir) = cli.jsonl_out {
        config.record.jsonl_out = Some(dir.clone());
    }
    if let Some(passthrough) = cli_engine_stderr_passthrough(cli) {
        config.engine.stderr_passthrough = passthrough;
    }
    if let Some(ref opts) = cli.options {
        for kv in opts.split(',') {
            if let Some((k, v)) = kv.split_once('=') {
                let value = if let Ok(n) = v.trim().parse::<i64>() {
                    toml::Value::Integer(n)
                } else if let Ok(b) = v.trim().parse::<bool>() {
                    toml::Value::Boolean(b)
                } else {
                    toml::Value::String(v.trim().to_string())
                };
                config.engine.options.insert(k.trim().to_string(), value);
            }
        }
    }
}

fn apply_env_overrides(config: &mut CsaClientConfig) {
    if let Ok(v) = std::env::var("CSA_HOST") {
        config.server.host = v;
    }
    if let Ok(v) = std::env::var("CSA_PORT")
        && let Ok(p) = v.parse()
    {
        config.server.port = p;
    }
    if let Ok(v) = std::env::var("CSA_ID") {
        config.server.id = v;
    }
    if let Ok(v) = std::env::var("CSA_PASSWORD") {
        config.server.password = v;
    }
}

fn init_logger(config: &CsaClientConfig) {
    use std::fs::OpenOptions;
    use std::io::Write;

    let level = match config.log.level.as_str() {
        "error" => log::LevelFilter::Error,
        "warn" => log::LevelFilter::Warn,
        "debug" => log::LevelFilter::Debug,
        "trace" => log::LevelFilter::Trace,
        _ => log::LevelFilter::Info,
    };

    // ログファイル（設定されていれば）— 日付ファイル名で日次ローテーション
    let log_dir = config.log.dir.clone();
    let log_file = if !log_dir.as_os_str().is_empty() {
        let _ = std::fs::create_dir_all(&log_dir);
        let date = chrono::Local::now().format("%Y-%m-%d");
        let path = log_dir.join(format!("csa_client_{date}.log"));
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok()
            .map(std::sync::Mutex::new)
    } else {
        None
    };
    let log_file = std::sync::Arc::new(log_file);
    let write_stdout = config.log.stdout;

    let mut builder = env_logger::Builder::new();
    builder.filter_level(level);
    builder.format(move |buf, record| {
        let ts = buf.timestamp_millis();
        let msg = format!("{ts} [{}] {}", record.level(), record.args());
        // ファイルに書く
        if let Some(ref file_mutex) = *log_file
            && let Ok(mut f) = file_mutex.lock()
        {
            let _ = writeln!(f, "{msg}");
        }
        // stdout に書く（env_logger は buf への書き込みで stdout 出力を制御）
        if write_stdout {
            writeln!(buf, "{msg}")
        } else {
            // buf に空文字を書いて空行出力を抑制
            write!(buf, "")
        }
    });
    builder.init();
}
