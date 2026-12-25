//! CSA セッション End-to-End テスト。
//!
//! `flavor = "current_thread"` + `LocalSet` でサーバーを起動し、同じタスク内から
//! `TcpStream` クライアントで接続・行送受信する。仮想時計は使わないが、各シナリオは
//! 数百ミリ秒以内に収束するため実時間でも安定する。

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use rshogi_csa_server::port::PlayerRateRecord;
use rshogi_csa_server::types::{GameName, PlayerName};
use rshogi_csa_server::{ClockSpec, FileKifuStorage, JsonlFloodgateHistoryStorage};
use rshogi_csa_server_tcp::auth::PlainPasswordHasher;
use rshogi_csa_server_tcp::broadcaster::InMemoryBroadcaster;
use rshogi_csa_server_tcp::rate_limit::IpLoginRateLimiter;
use rshogi_csa_server_tcp::server::{
    InMemoryPasswordStore, ServerConfig, SharedState, build_state, run_server_with_listener,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

/// テスト用 RateStorage。auth.rs のモックと同等。
mod support {
    use super::*;
    use rshogi_csa_server::error::StorageError;
    use rshogi_csa_server::port::{PlayerRateRecord, RateStorage};
    use std::cell::RefCell;

    pub struct MemRateStorage {
        data: RefCell<HashMap<String, PlayerRateRecord>>,
    }

    impl MemRateStorage {
        pub fn new(records: Vec<PlayerRateRecord>) -> Self {
            let mut map = HashMap::new();
            for r in records {
                map.insert(r.name.as_str().to_owned(), r);
            }
            Self {
                data: RefCell::new(map),
            }
        }
    }

    impl RateStorage for MemRateStorage {
        async fn load(&self, name: &PlayerName) -> Result<Option<PlayerRateRecord>, StorageError> {
            Ok(self.data.borrow().get(name.as_str()).cloned())
        }

        async fn save(&self, record: &PlayerRateRecord) -> Result<(), StorageError> {
            self.data.borrow_mut().insert(record.name.as_str().to_owned(), record.clone());
            Ok(())
        }

        async fn list_all(&self) -> Result<Vec<PlayerRateRecord>, StorageError> {
            Ok(self.data.borrow().values().cloned().collect())
        }
    }
}

/// 1 テスト用に一意な作業ディレクトリを作る。
fn unique_topdir(tag: &str) -> PathBuf {
    let pid = std::process::id();
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("rshogi_csa_tcp_e2e_{tag}_{pid}_{ts}"))
}

type TestState = SharedState<
    support::MemRateStorage,
    FileKifuStorage,
    InMemoryPasswordStore,
    JsonlFloodgateHistoryStorage,
>;

async fn spawn_server(tag: &str) -> (std::net::SocketAddr, PathBuf) {
    let (addr, topdir, _state) = spawn_server_with(tag, |_| {}).await;
    (addr, topdir)
}

/// `127.0.0.1:0` で bind したサーバーを立ち上げ、実際のアドレスを返す。
/// alice / bob / carol / admin のパスワードはすべて `pw`。
async fn spawn_server_with(
    tag: &str,
    adjust: impl FnOnce(&mut ServerConfig),
) -> (std::net::SocketAddr, PathBuf, Rc<TestState>) {
    let topdir = unique_topdir(tag);
    let players = ["alice", "bob", "carol", "admin"];
    let password_map: HashMap<_, _> =
        players.iter().map(|n| ((*n).to_owned(), "pw".to_owned())).collect();
    let rate_records = players
        .iter()
        .map(|n| PlayerRateRecord {
            name: PlayerName::new(*n),
            rate: 1500,
            wins: 0,
            losses: 0,
            last_game_id: None,
            last_modified: "2026-04-17T00:00:00Z".to_owned(),
        })
        .collect();
    // `127.0.0.1:0` を bind したまま実 addr を取得し、同じ listener をそのまま
    // サーバーに渡す。probe を drop してから run_server 内で再 bind すると、
    // その隙に並行テストが同じポートを掴んで「相手のサーバーに繋がる」事故
    // (kifu が別 topdir に書かれて NotFound) が起きるため。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = ServerConfig {
        bind_addr: addr,
        kifu_topdir: topdir.clone(),
        clock: ClockSpec::Countdown {
            total_time_sec: 60,
            byoyomi_sec: 10,
            black_total_time_sec: None,
            white_total_time_sec: None,
        },
        login_timeout: Duration::from_secs(10),
        agree_timeout: Duration::from_secs(30),
        ..ServerConfig::sensible_defaults()
    };
    adjust(&mut config);
    let state = Rc::new(build_state(
        config,
        support::MemRateStorage::new(rate_records),
        FileKifuStorage::new(topdir.clone()),
        InMemoryPasswordStore { map: password_map },
        Box::new(PlainPasswordHasher::new()),
        IpLoginRateLimiter::default_limits(),
        InMemoryBroadcaster::new(),
        None::<JsonlFloodgateHistoryStorage>,
    ));
    let _handle = run_server_with_listener(listener, state.clone()).await.expect("run_server");
    // accept ループが起動するまで少し待つ。
    tokio::time::sleep(Duration::from_millis(50)).await;
    (addr, topdir, state)
}

/// 進行中の対局が無くなる (棋譜の永続化まで終わる) のを待つ。
async fn wait_for_no_active_games(state: &TestState) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while state.active_game_count() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("active games did not drain");
}

/// 1 クライアント分の (reader, writer) ペア。
async fn connect(addr: std::net::SocketAddr) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let stream = TcpStream::connect(addr).await.expect("connect");
    let (r, w) = stream.into_split();
    (BufReader::new(r), w)
}

async fn send_line(writer: &mut OwnedWriteHalf, line: &str) {
    writer.write_all(line.as_bytes()).await.unwrap();
    writer.write_all(b"\r\n").await.unwrap();
    writer.flush().await.unwrap();
}

async fn read_line_raw(reader: &mut BufReader<OwnedReadHalf>) -> Option<String> {
    let mut buf = String::new();
    match tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut buf)).await {
        Ok(Ok(0)) => None,
        Ok(Ok(_)) => {
            let s = buf.trim_end_matches(['\r', '\n']).to_owned();
            Some(s)
        }
        Ok(Err(e)) => panic!("read_line error: {e}"),
        Err(_) => panic!("read_line timed out (buf so far: {buf:?})"),
    }
}

/// `BEGIN Game_Summary` … `END Game_Summary` の塊を丸ごと読み切る。
async fn drain_game_summary(reader: &mut BufReader<OwnedReadHalf>) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let line = read_line_raw(reader).await.expect("early eof in summary");
        let done = line == "END Game_Summary";
        out.push(line);
        if done {
            return out;
        }
    }
}

/// 指定の `expect` 行を観測するまで読み飛ばし（出現した行も返す）。
async fn read_until(reader: &mut BufReader<OwnedReadHalf>, expect: &str) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let line = read_line_raw(reader).await.expect("early eof");
        let done = line == expect;
        out.push(line);
        if done {
            return out;
        }
    }
}

/// `<token>,T<消費時間>` の行を観測するまで読み飛ばし、消費時間を返す。
async fn read_move(reader: &mut BufReader<OwnedReadHalf>, token: &str) -> u64 {
    let prefix = format!("{token},T");
    loop {
        let line = read_line_raw(reader).await.expect("early eof");
        if let Some(spent) = line.strip_prefix(&prefix) {
            return spent.parse().unwrap_or_else(|_| panic!("bad move line: {line:?}"));
        }
    }
}

/// ファイルが現れるまで短ポーリングで待機する。非同期書き込み完了タイミング
/// のばらつきを吸収する。上限 2 秒 (40 × 50ms)。
async fn wait_for_file_text(path: &std::path::Path) -> String {
    for _ in 0..40 {
        if let Ok(body) = tokio::fs::read_to_string(path).await {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::fs::read_to_string(path)
        .await
        .unwrap_or_else(|e| panic!("expected file {path:?} after wait: {e}"))
}

/// `<topdir>/YYYY/MM/DD/<game_id>.csa` の書き込みを tokio::fs 非同期経路で
/// 再帰的に探す。current-thread ランタイムでも executor を塞がない。
async fn find_csa_file_recursive(root: &std::path::Path, game_id: &str) -> Option<PathBuf> {
    let target = format!("{game_id}.csa");
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = tokio::fs::read_dir(&dir).await.ok()?;
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let file_type = match entry.file_type().await {
                Ok(ft) => ft,
                Err(_) => continue,
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|s| s.to_str()) == Some(target.as_str()) {
                return Some(path);
            }
        }
    }
    None
}

/// 指定 game_id の CSA 棋譜ファイルが書き込まれるのを待って読み出す。
async fn wait_for_csa_text(topdir: &std::path::Path, game_id: &str) -> String {
    for _ in 0..40 {
        if let Some(path) = find_csa_file_recursive(topdir, game_id).await
            && let Ok(body) = tokio::fs::read_to_string(&path).await
        {
            return body;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let path = find_csa_file_recursive(topdir, game_id)
        .await
        .unwrap_or_else(|| panic!("csa file for game_id {game_id} not found under {topdir:?}"));
    tokio::fs::read_to_string(path).await.unwrap()
}

fn run_local<F, Fut>(f: F)
where
    F: FnOnce() -> Fut + 'static,
    Fut: std::future::Future<Output = ()> + 'static,
{
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let local = tokio::task::LocalSet::new();
    local.block_on(&rt, async move { f().await });
}

#[test]
fn login_auth_failure_on_bad_password() {
    run_local(|| async {
        let (addr, topdir) = spawn_server("badpw").await;
        let (mut r, mut w) = connect(addr).await;
        send_line(&mut w, "LOGIN alice+g1+black badpw").await;
        let resp = read_line_raw(&mut r).await.unwrap();
        assert_eq!(resp, "LOGIN:incorrect");
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn kifu_and_zerozero_list_match_format_contract() {
    run_local(|| async {
        let (addr, topdir, state) = spawn_server_with("kifu_fmt", |_| {}).await;
        let (mut rb, mut wb) = connect(addr).await;
        send_line(&mut wb, "LOGIN alice+g1+black pw").await;
        let _ = read_line_raw(&mut rb).await;
        let (mut rw, mut ww) = connect(addr).await;
        send_line(&mut ww, "LOGIN bob+g1+white pw").await;
        let _ = read_line_raw(&mut rw).await;
        let _ = drain_game_summary(&mut rb).await;
        let _ = drain_game_summary(&mut rw).await;
        send_line(&mut wb, "AGREE").await;
        send_line(&mut ww, "AGREE").await;
        let start_b = read_line_raw(&mut rb).await.unwrap();
        let _ = read_line_raw(&mut rw).await;
        let game_id = start_b.trim_start_matches("START:").to_owned();

        // 1 手指してから Black が投了 → 黒投了負け。
        send_line(&mut wb, "+7776FU").await;
        let black_spent = read_move(&mut rb, "+7776FU").await;
        assert_eq!(read_move(&mut rw, "+7776FU").await, black_spent);
        send_line(&mut ww, "-3334FU").await;
        let white_spent = read_move(&mut rb, "-3334FU").await;
        assert_eq!(read_move(&mut rw, "-3334FU").await, white_spent);
        send_line(&mut wb, "%TORYO").await;
        let _ = read_until(&mut rb, "#LOSE").await;
        wait_for_no_active_games(&state).await;

        // 棋譜の場所は YYYY/MM/DD/<game_id>.csa（game_id は YYYYMMDDHHMMSS+連番）。
        // 「format contract」として日付ディレクトリ配置も検証対象に含めるため、
        // 再帰探索ではなく game_id から組み立てた具体パスをポーリングする。
        // `relative_kifu_path` が壊れて別ディレクトリへ書き出すような回帰は、ここで
        // タイムアウト → panic で検知される。
        let yyyy = &game_id[0..4];
        let mm = &game_id[4..6];
        let dd = &game_id[6..8];
        let csa_path = topdir.join(yyyy).join(mm).join(dd).join(format!("{game_id}.csa"));
        let csa = wait_for_file_text(&csa_path).await;
        // V2.2 ヘッダ、プレイヤ名、2 手、%TORYO の存在を確認。
        assert!(csa.starts_with("V2.2\n"));
        assert!(csa.contains("\nN+alice\n"));
        assert!(csa.contains("\nN-bob\n"));
        assert!(csa.contains(&format!("\n+7776FU,T{black_spent}\n")));
        assert!(csa.contains(&format!("\n-3334FU,T{white_spent}\n")));
        assert!(csa.contains("\n%TORYO\n"));
        // 00LIST 1 行がフォーマット契約 (スペース区切り 6 カラム、末尾 #RESIGN) に従う。
        let zerozero = wait_for_file_text(&topdir.join("00LIST")).await;
        let line = zerozero.lines().last().unwrap();
        let cols: Vec<_> = line.split(' ').collect();
        assert_eq!(cols.len(), 6, "00LIST format expects 6 columns: {line}");
        assert_eq!(cols[5], "#RESIGN");
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn agree_total_window_is_not_reset_by_peer_keepalive() {
    // `agree_timeout` は Game_Summary 送信時点からの総待機窓であり、
    // 片方が KEEPALIVE を連打してももう一方の AGREE を無期限待ちにしないこと。
    run_local(|| async {
        let (addr, topdir, _state) = spawn_server_with("agree_total_window", |config| {
            config.agree_timeout = Duration::from_millis(300);
        })
        .await;
        let (mut rb, mut wb) = connect(addr).await;
        send_line(&mut wb, "LOGIN alice+g1+black pw").await;
        assert_eq!(read_line_raw(&mut rb).await.unwrap(), "LOGIN:alice OK");
        let (mut rw, mut ww) = connect(addr).await;
        send_line(&mut ww, "LOGIN bob+g1+white pw").await;
        assert_eq!(read_line_raw(&mut rw).await.unwrap(), "LOGIN:bob OK");
        let _ = drain_game_summary(&mut rb).await;
        let _ = drain_game_summary(&mut rw).await;

        // 窓よりずっと長く KEEPALIVE を送り続け、その途中で REJECT が届くことを見る。
        let keepalive = async {
            for _ in 0..60 {
                send_line(&mut ww, "").await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let line = tokio::select! {
            line = read_line_raw(&mut rw) => line.unwrap(),
            () = keepalive => panic!("KEEPALIVE で AGREE の待機窓が延びている"),
        };
        assert!(line.starts_with("REJECT:"), "expected REJECT, got {line:?}");

        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn waiter_disconnect_is_cleaned_up_and_allows_relogin() {
    // 先着プレイヤが相手待ち中に切断したとき、待機プールと League から明示的に除去される
    // こと。さもなければ同一 handle の再 LOGIN が already_logged_in で失敗する。
    run_local(|| async {
        let (addr, topdir) = spawn_server("waiter_disc").await;
        // 1 人目 alice が GameWaiting に入る。
        let (mut ra, mut wa) = connect(addr).await;
        send_line(&mut wa, "LOGIN alice+g1+black pw").await;
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "LOGIN:alice OK");
        // alice 切断。
        drop(wa);
        drop(ra);

        // サーバーが切断を検知するまでは already_logged_in が返り得るので、通るまで試す。
        // 試行回数は IP あたりの LOGIN レート制限に掛からない範囲に収める。
        let mut resp = String::new();
        for _ in 0..8 {
            let (mut ra2, mut wa2) = connect(addr).await;
            send_line(&mut wa2, "LOGIN alice+g1+black pw").await;
            resp = read_line_raw(&mut ra2).await.unwrap();
            if resp == "LOGIN:alice OK" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert_eq!(resp, "LOGIN:alice OK");
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

/// alice / bob をマッチ成立させて AGREE まで進め、(reader_black, writer_black,
/// reader_white, writer_white, game_id) を返すテストハーネス。
/// 終局系 E2E テストで共通のセットアップを削減するため。
async fn login_match_agree(
    addr: std::net::SocketAddr,
) -> (
    BufReader<OwnedReadHalf>,
    OwnedWriteHalf,
    BufReader<OwnedReadHalf>,
    OwnedWriteHalf,
    String,
) {
    let (mut rb, mut wb) = connect(addr).await;
    send_line(&mut wb, "LOGIN alice+g1+black pw").await;
    assert_eq!(read_line_raw(&mut rb).await.unwrap(), "LOGIN:alice OK");
    let (mut rw, mut ww) = connect(addr).await;
    send_line(&mut ww, "LOGIN bob+g1+white pw").await;
    assert_eq!(read_line_raw(&mut rw).await.unwrap(), "LOGIN:bob OK");
    let _ = drain_game_summary(&mut rb).await;
    let _ = drain_game_summary(&mut rw).await;
    send_line(&mut wb, "AGREE").await;
    send_line(&mut ww, "AGREE").await;
    let start_b = read_line_raw(&mut rb).await.unwrap();
    let _ = read_line_raw(&mut rw).await.unwrap();
    let game_id = start_b.trim_start_matches("START:").to_owned();
    (rb, wb, rw, ww, game_id)
}

#[test]
fn monitor2_subscribes_and_receives_moves_and_chat() {
    // x1 クライアント carol が `%%MONITOR2ON <game_id>` で対局に購読し、
    // (a) 指し手 broadcast (`+7776FU,T<消費時間>`) を受信する
    // (b) `%%CHAT <msg>` で自身が送ったメッセージが自身に echo される
    // (c) `%%MONITOR2OFF` で購読を解除できる
    // を end-to-end で検証する。
    run_local(|| async {
        let (addr, topdir) = spawn_server("monitor2").await;

        // 対局セットアップ (alice vs bob)。white は対局中に指さないので writer は使わない。
        let (mut rb, mut wb, mut rw, _ww, game_id) = login_match_agree(addr).await;

        // 観戦者 carol は x1 で login。game_name は対局と同じにする必要は無い
        // (異なる game_name なので直接マッチは成立せず、x1 waiter として留まる)。
        let (mut rc, mut wc) = connect(addr).await;
        send_line(&mut wc, "LOGIN carol+obs+black pw x1").await;
        assert_eq!(read_line_raw(&mut rc).await.unwrap(), "LOGIN:carol OK");

        // `%%MONITOR2ON <game_id>` → `##[MONITOR2] BEGIN <game_id>` + END。
        send_line(&mut wc, &format!("%%MONITOR2ON {game_id}")).await;
        let begin = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(begin, format!("##[MONITOR2] BEGIN {game_id}"));
        let end = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(end, "##[MONITOR2] END");

        // 対局者が着手すると、broadcast (Spectators 宛て) で observer にも届く。
        send_line(&mut wb, "+7776FU").await;
        let spent = read_move(&mut rb, "+7776FU").await;
        assert_eq!(read_move(&mut rw, "+7776FU").await, spent);
        assert_eq!(read_move(&mut rc, "+7776FU").await, spent);

        // `%%CHAT` → `##[CHAT] carol: hello` を observer 自身が echo 受信する
        // (subscriber に自身が含まれる contract)。
        send_line(&mut wc, "%%CHAT hello").await;
        let mut saw_chat = false;
        for _ in 0..10 {
            let line = read_line_raw(&mut rc).await.unwrap();
            if line == "##[CHAT] carol: hello" {
                saw_chat = true;
                break;
            }
            if line == format!("##[CHAT] OK {game_id}") {
                // OK 応答自体はあり得る順序。続きを読む。
                continue;
            }
            if line == "##[CHAT] END" {
                continue;
            }
        }
        assert!(saw_chat, "did not observe CHAT echo");

        // `%%MONITOR2OFF <game_id>` → `##[MONITOR2OFF] <game_id>` + END。
        send_line(&mut wc, &format!("%%MONITOR2OFF {game_id}")).await;
        let off = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(off, format!("##[MONITOR2OFF] {game_id}"));
        let off_end = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(off_end, "##[MONITOR2OFF] END");

        // 対局を投了で畳んでテスト clean-up する。
        send_line(&mut wb, "%TORYO").await;
        let _ = read_until(&mut rb, "#LOSE").await;
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn monitor2_removes_subscriber_from_matchmaking_pool() {
    // x1 waiter は LOGIN で一旦 WaitingPool に入るが、`%%MONITOR2ON` が成立
    // した時点で観戦者扱いになるため pool から除外しなければならない。
    // 除外しないと、同一 game_name + 相補色で後続プレイヤが LOGIN したとき
    // 観戦者が対局者として選ばれてしまう。
    //
    // このテストでは alice/bob 対局進行中に carol が同じ `g1`+`black` で x1
    // LOGIN (alice と同色 = bob と相補)。`%%MONITOR2ON` で observer 化した後、
    // carol が `%%WHO` で自分の status を確認し `waiting:g1` が出ないことを
    // 確認する (= pool から正しく抜けている)。
    run_local(|| async {
        let (addr, topdir) = spawn_server("monitor2_no_match").await;

        // alice vs bob のメイン対局。
        let (_rb, _wb, _rw, _ww, game_id) = login_match_agree(addr).await;

        // carol が相補色候補として pool に入る (現時点では `waiting:g1`)。
        let (mut rc, mut wc) = connect(addr).await;
        send_line(&mut wc, "LOGIN carol+g1+black pw x1").await;
        assert_eq!(read_line_raw(&mut rc).await.unwrap(), "LOGIN:carol OK");

        // observer 化。pool から外れる。
        send_line(&mut wc, &format!("%%MONITOR2ON {game_id}")).await;
        assert_eq!(read_line_raw(&mut rc).await.unwrap(), format!("##[MONITOR2] BEGIN {game_id}"));
        let _ = read_line_raw(&mut rc).await.unwrap(); // END

        // %%WHO で carol の status を確認。observer 化済みなら `waiting:g1` は
        // 出ないはず (pool から抜けているので League の GameWaiting 状態ではない)。
        send_line(&mut wc, "%%WHO").await;
        let mut lines = Vec::new();
        for _ in 0..20 {
            let l = read_line_raw(&mut rc).await.unwrap();
            let end = l == "##[WHO] END";
            lines.push(l);
            if end {
                break;
            }
        }
        let has_waiting_carol = lines.iter().any(|l| l == "##[WHO] carol waiting:g1");
        assert!(!has_waiting_carol, "observer carol must not appear as waiting: {lines:?}");

        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn setbuoy_from_non_admin_is_permission_denied() {
    // 非 admin (carol) が %%SETBUOY を投げると PERMISSION_DENIED で弾かれ、
    // その後 %%GETBUOYCOUNT は NOT_FOUND (登録されていない)。
    run_local(|| async {
        let (addr, topdir, _state) = spawn_server_with("buoy_non_admin", |config| {
            config.admin_handles = vec!["admin".to_owned()];
        })
        .await;
        let (mut rc, mut wc) = connect(addr).await;
        send_line(&mut wc, "LOGIN carol+obs+black pw x1").await;
        assert_eq!(read_line_raw(&mut rc).await.unwrap(), "LOGIN:carol OK");

        // `%%SETBUOY` は <game_name> <moves> <count> が最低 3 トークン必要なので、
        // パース通過させる最小形で投げる (非 admin は SETBUOY のパスに入る前に
        // permission で弾かれる)。
        send_line(&mut wc, "%%SETBUOY bad-buoy +7776FU 3").await;
        let resp = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(resp, "##[SETBUOY] PERMISSION_DENIED bad-buoy");
        let _ = read_line_raw(&mut rc).await.unwrap();

        // 登録されていないことを GETBUOYCOUNT で再確認 (参照は権限不要)。
        send_line(&mut wc, "%%GETBUOYCOUNT bad-buoy").await;
        let q = read_line_raw(&mut rc).await.unwrap();
        assert_eq!(q, "##[GETBUOYCOUNT] NOT_FOUND bad-buoy");
        let _ = read_line_raw(&mut rc).await.unwrap();

        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn fork_creates_single_use_buoy_from_existing_game() {
    run_local(|| async {
        let (addr, topdir, _state) = spawn_server_with("fork_from_kifu", |config| {
            config.admin_handles = vec!["admin".to_owned()];
        })
        .await;

        let (mut rb, mut wb, mut rw, mut ww, source_game_id) = login_match_agree(addr).await;
        send_line(&mut wb, "+7776FU").await;
        let _ = read_move(&mut rb, "+7776FU").await;
        let _ = read_move(&mut rw, "+7776FU").await;
        send_line(&mut ww, "%TORYO").await;
        let _ = read_until(&mut rb, "#WIN").await;
        let _ = read_until(&mut rw, "#LOSE").await;

        // 固定 sleep だと並行実行下で persist_kifu 完了前に %%FORK が走り、
        // kifu_storage.load が NotFound を返して `##[FORK] NOT_FOUND` に落ちる
        // race が出る。CSA ファイル書き込みを polling で待つ。
        let _ = wait_for_csa_text(&topdir, &source_game_id).await;

        let (mut ra, mut wa) = connect(addr).await;
        send_line(&mut wa, "LOGIN admin+obs+black pw x1").await;
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "LOGIN:admin OK");
        send_line(&mut wa, &format!("%%FORK {} forked 1", source_game_id)).await;
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[FORK] OK forked 1");
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[FORK] END");
        send_line(&mut wa, "%%GETBUOYCOUNT forked").await;
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[GETBUOYCOUNT] forked 1");
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[GETBUOYCOUNT] END");

        let (mut rb2, mut wb2) = connect(addr).await;
        send_line(&mut wb2, "LOGIN alice+forked+black pw").await;
        assert_eq!(read_line_raw(&mut rb2).await.unwrap(), "LOGIN:alice OK");
        let (mut rw2, mut ww2) = connect(addr).await;
        send_line(&mut ww2, "LOGIN bob+forked+white pw").await;
        assert_eq!(read_line_raw(&mut rw2).await.unwrap(), "LOGIN:bob OK");
        let s_black = drain_game_summary(&mut rb2).await;
        let s_white = drain_game_summary(&mut rw2).await;
        assert!(s_black.iter().any(|l| l == "To_Move:-"), "forked black summary: {s_black:?}");
        assert!(s_white.iter().any(|l| l == "To_Move:-"), "forked white summary: {s_white:?}");

        send_line(&mut wa, "%%GETBUOYCOUNT forked").await;
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[GETBUOYCOUNT] forked 0");
        assert_eq!(read_line_raw(&mut ra).await.unwrap(), "##[GETBUOYCOUNT] END");

        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn graceful_shutdown_waits_for_in_flight_game_and_persists_kifu() {
    // in-flight 対局が走っている最中に shutdown を起動したケース。
    // graceful shutdown の中核契約 (棋譜を落とさない) が機能するかを検証する。
    run_local(|| async {
        let (addr, topdir, state) = spawn_server_with("graceful_shutdown_inflight", |_| {}).await;
        let (mut rb, mut wb, mut rw, mut ww, game_id) = login_match_agree(addr).await;

        send_line(&mut wb, "+7776FU,T0").await;
        let _ = read_move(&mut rb, "+7776FU").await;
        let _ = read_move(&mut rw, "+7776FU").await;

        // 対局中に shutdown を起動。active_drive_tasks は 1 のまま。
        assert_eq!(state.active_game_count(), 1);
        state.shutdown.trigger();

        // 投了で対局を正常終了させる。
        send_line(&mut ww, "%TORYO").await;
        let _ = read_until(&mut rb, "#WIN").await;
        let _ = read_until(&mut rw, "#LOSE").await;

        wait_for_no_active_games(&state).await;

        // 棋譜と 00LIST が書き込まれていることを確認。graceful shutdown が
        // persist_kifu の完了を待っていた証拠。
        let csa = wait_for_csa_text(&topdir, &game_id).await;
        assert!(csa.contains("N+alice"), "kifu body missing alice: {csa}");
        assert!(csa.contains("%TORYO"), "kifu body missing TORYO: {csa}");
        let zerozero = wait_for_file_text(&topdir.join("00LIST")).await;
        assert!(zerozero.contains(&game_id), "00LIST missing game_id: {zerozero}");

        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

async fn spawn_server_with_reconnect_grace(
    tag: &str,
    grace: Duration,
) -> (std::net::SocketAddr, PathBuf, Rc<TestState>) {
    spawn_server_with(tag, |config| {
        config.reconnect_grace_duration = grace;
        config.time_margin_ms = 0;
    })
    .await
}

/// `BEGIN Game_Summary` の lines 配列から `<field>:` 行の値を取り出す。
fn extract_summary_field(lines: &[String], field: &str) -> Option<String> {
    let prefix = format!("{field}:");
    lines.iter().find_map(|l| l.strip_prefix(&prefix).map(str::to_owned))
}

/// alice/bob を LOGIN → AGREE → START まで進めて `(game_id, alice_token)` を返す共通手順。
/// ra/wa/rb/wb の transport は呼び出し側が管理する。
async fn establish_match_and_capture_alice_token(
    ra: &mut BufReader<OwnedReadHalf>,
    wa: &mut OwnedWriteHalf,
    rb: &mut BufReader<OwnedReadHalf>,
    wb: &mut OwnedWriteHalf,
) -> (String, String) {
    let (game_id, alice_token, _) = establish_match_and_capture_tokens(ra, wa, rb, wb).await;
    (game_id, alice_token)
}

async fn establish_match_and_capture_tokens(
    ra: &mut BufReader<OwnedReadHalf>,
    wa: &mut OwnedWriteHalf,
    rb: &mut BufReader<OwnedReadHalf>,
    wb: &mut OwnedWriteHalf,
) -> (String, String, String) {
    send_line(wa, "LOGIN alice+g1+black pw").await;
    send_line(wb, "LOGIN bob+g1+white pw").await;
    assert_eq!(read_line_raw(ra).await.unwrap(), "LOGIN:alice OK");
    assert_eq!(read_line_raw(rb).await.unwrap(), "LOGIN:bob OK");
    let alice_lines = drain_game_summary(ra).await;
    let bob_lines = drain_game_summary(rb).await;
    let game_id = extract_summary_field(&alice_lines, "Game_ID").expect("Game_ID line");
    let alice_token =
        extract_summary_field(&alice_lines, "Reconnect_Token").expect("Reconnect_Token line");
    let bob_token =
        extract_summary_field(&bob_lines, "Reconnect_Token").expect("Reconnect_Token line");
    send_line(wa, "AGREE").await;
    send_line(wb, "AGREE").await;
    let _ = read_until(ra, &format!("START:{game_id}")).await;
    let _ = read_until(rb, &format!("START:{game_id}")).await;
    (game_id, alice_token, bob_token)
}

#[test]
fn reconnect_grace_rejects_token_mismatch_and_preserves_pending_state() {
    // 切断 → 不正 token を持つ LOGIN は `LOGIN:incorrect reconnect_token_mismatch` で
    // 拒否され、grace registry エントリは温存される。後続で正しい token を持って
    // 再接続すれば対局を再開できる。
    run_local(|| async {
        let (addr, topdir, _state) =
            spawn_server_with_reconnect_grace("reconnect_mismatch", Duration::from_secs(5)).await;
        let (mut ra, mut wa) = connect(addr).await;
        let (mut rb, mut wb) = connect(addr).await;
        let (game_id, alice_token) =
            establish_match_and_capture_alice_token(&mut ra, &mut wa, &mut rb, &mut wb).await;
        drop(ra);
        drop(wa);
        tokio::time::sleep(Duration::from_millis(100)).await;

        // 1. 不正 token (alice_token と 1 文字違い) で LOGIN reconnect。
        let bad_token = {
            let mut t = alice_token.clone();
            // hex 1 文字を確実に別の値へ書き換える。
            let last = t.pop().unwrap();
            let replacement = if last == 'a' { 'b' } else { 'a' };
            t.push(replacement);
            t
        };
        let (mut rx, mut wx) = connect(addr).await;
        send_line(&mut wx, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{bad_token}"))
            .await;
        // 拒否経路: `LOGIN:<handle> OK` は送出されず、即 `LOGIN:incorrect reconnect_rejected`
        // のみ届く (拒否理由は side-channel 防止のため wire 上は統一)。
        assert_eq!(read_line_raw(&mut rx).await.unwrap(), "LOGIN:incorrect reconnect_rejected");
        drop(rx);
        drop(wx);

        // 2. registry が消えていないことを正しい token での再接続成功で確認する。
        let (mut ra2, mut wa2) = connect(addr).await;
        send_line(&mut wa2, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{alice_token}"))
            .await;
        assert_eq!(read_line_raw(&mut ra2).await.unwrap(), "LOGIN:alice OK");
        let _ = drain_game_summary(&mut ra2).await;
        // Reconnect_State block をスキップして対局継続できることを確認。
        let begin = read_line_raw(&mut ra2).await.unwrap();
        assert_eq!(begin, "BEGIN Reconnect_State");
        let _ = read_until(&mut ra2, "END Reconnect_State").await;

        // 後始末: bob 投了で alice (黒) が勝者として `#WIN` を受け取る。
        send_line(&mut wb, "%TORYO").await;
        let _ = read_until(&mut ra2, "#WIN").await;
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

/// `%%CHALLENGE` で発行された応答 1 行 (`CHALLENGE:OK <token> <ttl>`) から
/// token (24 桁小文字 hex) を抜き出す。malformed なら panic。
fn extract_challenge_token(line: &str) -> String {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(tokens.len(), 3, "unexpected CHALLENGE response: {line:?}");
    assert_eq!(tokens[0], "CHALLENGE:OK", "unexpected CHALLENGE response: {line:?}");
    assert_eq!(tokens[1].len(), 24, "token length: {line:?}");
    tokens[1].to_owned()
}

/// inviter / opponent 双方の Game_Summary を読み切り、それぞれが受け取った
/// `Your_Turn:+`/`Your_Turn:-` 行から「+ 側 (= Black 側) はどちらか」を判定する。
/// 戻り値: `true` ならば inviter (alice) が `+` を受け取った (= alice = Black)。
fn alice_is_black_side(inviter_summary: &[String], opponent_summary: &[String]) -> bool {
    let inviter_plus = inviter_summary.iter().any(|l| l == "Your_Turn:+");
    let inviter_minus = inviter_summary.iter().any(|l| l == "Your_Turn:-");
    let opp_plus = opponent_summary.iter().any(|l| l == "Your_Turn:+");
    let opp_minus = opponent_summary.iter().any(|l| l == "Your_Turn:-");
    assert!(
        (inviter_plus && opp_minus && !inviter_minus && !opp_plus)
            || (inviter_minus && opp_plus && !inviter_plus && !opp_minus),
        "exactly one side must hold Your_Turn:+ (inviter={inviter_summary:?}, opp={opponent_summary:?})",
    );
    inviter_plus
}

#[test]
fn private_match_full_flow_with_explicit_color() {
    run_local(|| async {
        let result = tokio::time::timeout(Duration::from_secs(10), async {
            let (addr, topdir, _state) = spawn_server_with("private_full_explicit", |config| {
                config.clock_presets.insert(
                    GameName::new("byoyomi-600-10"),
                    ClockSpec::Countdown {
                        total_time_sec: 600,
                        byoyomi_sec: 10,
                        black_total_time_sec: None,
                        white_total_time_sec: None,
                    },
                );
            })
            .await;

            // inviter (alice) が `_challenge` LOGIN → token 発行。
            let (mut r0, mut w0) = connect(addr).await;
            send_line(&mut w0, "LOGIN alice+_challenge+black pw x1").await;
            assert_eq!(read_line_raw(&mut r0).await.unwrap(), "LOGIN:alice OK");
            send_line(&mut w0, "%%CHALLENGE bob black byoyomi-600-10").await;
            let token = extract_challenge_token(&read_line_raw(&mut r0).await.unwrap());
            // issuance 接続は不要なので明示 drop。
            drop(w0);
            drop(r0);
            tokio::time::sleep(Duration::from_millis(50)).await;

            // 招待されていない carol は token を知っていても入れない。
            let (mut rc, mut wc) = connect(addr).await;
            send_line(&mut wc, &format!("LOGIN carol+private-{token}+free pw")).await;
            assert_eq!(read_line_raw(&mut rc).await.unwrap(), "LOGIN:incorrect not_invited");

            // alice (inviter) が `private-<token>+free` LOGIN。先着 → waiter として登録。
            let (mut ra, mut wa) = connect(addr).await;
            send_line(&mut wa, &format!("LOGIN alice+private-{token}+free pw")).await;
            assert_eq!(read_line_raw(&mut ra).await.unwrap(), "LOGIN:alice OK");

            // bob (opponent) が `private-<token>+free` LOGIN。後着 → matchmaker。
            let (mut rb, mut wb) = connect(addr).await;
            send_line(&mut wb, &format!("LOGIN bob+private-{token}+free pw")).await;
            assert_eq!(read_line_raw(&mut rb).await.unwrap(), "LOGIN:bob OK");

            // 双方の Game_Summary を読み切る。inviter_color = Black なので
            // alice = Black、bob = White で確定するはず。
            let s_alice = drain_game_summary(&mut ra).await;
            let s_bob = drain_game_summary(&mut rb).await;
            assert!(
                alice_is_black_side(&s_alice, &s_bob),
                "inviter_color=Black なので alice 側が Your_Turn:+ を受けるはず",
            );

            // 双方 AGREE → START:<game_id>。
            send_line(&mut wa, "AGREE").await;
            send_line(&mut wb, "AGREE").await;
            let start_a = read_line_raw(&mut ra).await.unwrap();
            let start_b = read_line_raw(&mut rb).await.unwrap();
            assert!(start_a.starts_with("START:"), "alice START line: {start_a:?}");
            assert_eq!(start_a, start_b);
            assert!(!start_a.trim_start_matches("START:").is_empty());

            // マッチ成立で token は消費済みになる。
            let (mut rc, mut wc) = connect(addr).await;
            send_line(&mut wc, &format!("LOGIN carol+private-{token}+free pw")).await;
            assert_eq!(read_line_raw(&mut rc).await.unwrap(), "LOGIN:incorrect challenge_expired");

            let _ = tokio::fs::remove_dir_all(&topdir).await;
        })
        .await;
        assert!(result.is_ok(), "private_match_full_flow_with_explicit_color timed out");
    });
}

#[test]
fn off_turn_disconnect_keeps_moves_live_and_resumes_latest_position() {
    run_local(|| async {
        let (addr, topdir, state) = spawn_server_with("reconnect_active_move", |config| {
            config.reconnect_grace_duration = Duration::from_secs(5);
            config.time_margin_ms = 0;
            config.clock = ClockSpec::Countdown {
                total_time_sec: 60,
                byoyomi_sec: 0,
                black_total_time_sec: None,
                white_total_time_sec: None,
            };
        })
        .await;
        let (mut ra, mut wa) = connect(addr).await;
        let (mut rb, mut wb) = connect(addr).await;
        let (game_id, token) =
            establish_match_and_capture_alice_token(&mut ra, &mut wa, &mut rb, &mut wb).await;
        send_line(&mut wa, "+7776FU").await;
        let black_spent = read_move(&mut rb, "+7776FU").await;
        drop(ra);
        drop(wa);
        tokio::time::sleep(Duration::from_millis(100)).await;
        send_line(&mut wb, "-3334FU").await;
        let white_spent = read_move(&mut rb, "-3334FU").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (mut resumed, mut writer) = connect(addr).await;
        send_line(&mut writer, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{token}"))
            .await;
        assert_eq!(read_line_raw(&mut resumed).await.unwrap(), "LOGIN:alice OK");
        let summary = drain_game_summary(&mut resumed).await;
        assert!(summary.iter().any(|line| line.starts_with("P4") && line.contains("-FU")));
        let snapshot = read_until(&mut resumed, "END Reconnect_State").await;
        assert!(snapshot.iter().any(|line| line == "Last_Move:-3334FU"));
        assert!(snapshot.iter().any(|line| line == "Current_Turn:+"));
        let main_ms: u64 = extract_summary_field(&snapshot, "Black_Time_Remaining_Ms")
            .unwrap()
            .parse()
            .unwrap();
        let remaining_ms: u64 = extract_summary_field(&snapshot, "Current_Turn_Remaining_Ms")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(main_ms, 60_000 - black_spent * 1_000);
        // 消費時間は秒未満を切り捨てるので、手番の開始時は持ち時間より 1 秒近く長い。
        assert!(remaining_ms > 0 && remaining_ms <= main_ms + 700, "{remaining_ms}");
        send_line(&mut writer, "%TORYO").await;
        read_until(&mut rb, "#WIN").await;
        wait_for_no_active_games(&state).await;
        let list = wait_for_file_text(&topdir.join("00LIST")).await;
        assert_eq!(list.lines().filter(|line| line.contains(&game_id)).count(), 1);
        let kifu = wait_for_csa_text(&topdir, &game_id).await;
        let expected = format!("-3334FU,T{white_spent}");
        assert_eq!(kifu.lines().filter(|line| *line == expected).count(), 1);
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn grace_game_end_rejects_reconnect_without_sending_a_snapshot() {
    run_local(|| async {
        for (tag, grace, resign, result, cause) in [
            ("grace", Duration::from_millis(300), false, "#WIN", "#ABNORMAL"),
            ("resign", Duration::from_secs(5), true, "#LOSE", "#RESIGN"),
        ] {
            let (addr, topdir, state) =
                spawn_server_with_reconnect_grace(&format!("reconnect_end_{tag}"), grace).await;
            let (mut ra, mut wa) = connect(addr).await;
            let (mut rb, mut wb) = connect(addr).await;
            let (game_id, token) =
                establish_match_and_capture_alice_token(&mut ra, &mut wa, &mut rb, &mut wb).await;
            send_line(&mut wa, "+7776FU").await;
            let spent = read_move(&mut rb, "+7776FU").await;
            drop(ra);
            drop(wa);
            tokio::time::sleep(Duration::from_millis(100)).await;
            if resign {
                send_line(&mut wb, "%TORYO").await;
            }
            let lines = read_until(&mut rb, result).await;
            assert!(lines.iter().any(|line| line == cause), "{lines:?}");
            let (mut retry, mut writer) = connect(addr).await;
            send_line(&mut writer, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{token}"))
                .await;
            let reply = read_line_raw(&mut retry).await.unwrap();
            assert!(reply.starts_with("LOGIN:incorrect reconnect_"), "{reply}");
            wait_for_no_active_games(&state).await;
            let list = wait_for_file_text(&topdir.join("00LIST")).await;
            assert_eq!(list.lines().filter(|line| line.contains(&game_id)).count(), 1);
            assert!(list.contains(cause), "{list}");
            let kifu = wait_for_csa_text(&topdir, &game_id).await;
            let expected = format!("+7776FU,T{spent}");
            assert_eq!(kifu.lines().filter(|line| *line == expected).count(), 1);
            let _ = tokio::fs::remove_dir_all(&topdir).await;
        }
    });
}

#[test]
fn both_disconnected_players_still_finish_and_persist_once() {
    run_local(|| async {
        let (addr, topdir, state) =
            spawn_server_with_reconnect_grace("reconnect_both_closed", Duration::from_millis(500))
                .await;
        let (mut ra, mut wa) = connect(addr).await;
        let (mut rb, mut wb) = connect(addr).await;
        let (game_id, token) =
            establish_match_and_capture_alice_token(&mut ra, &mut wa, &mut rb, &mut wb).await;
        drop(ra);
        drop(wa);
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(rb);
        drop(wb);
        wait_for_no_active_games(&state).await;
        let list = wait_for_file_text(&topdir.join("00LIST")).await;
        assert_eq!(list.lines().filter(|line| line.contains(&game_id)).count(), 1);
        assert!(list.contains("#ABNORMAL"));
        let (mut retry, mut writer) = connect(addr).await;
        send_line(&mut writer, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{token}"))
            .await;
        assert!(
            read_line_raw(&mut retry)
                .await
                .unwrap()
                .starts_with("LOGIN:incorrect reconnect_")
        );
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn zero_grace_disconnect_notifies_survivor_and_persists_once() {
    run_local(|| async {
        for disconnect_black in [true, false] {
            let (addr, topdir, state) =
                spawn_server_with_reconnect_grace("zero_grace_disconnect", Duration::ZERO).await;
            let (mut black_reader, mut black_writer) = connect(addr).await;
            let (mut white_reader, mut white_writer) = connect(addr).await;
            send_line(&mut black_writer, "LOGIN alice+g1+black pw").await;
            send_line(&mut white_writer, "LOGIN bob+g1+white pw").await;
            assert_eq!(read_line_raw(&mut black_reader).await.unwrap(), "LOGIN:alice OK");
            assert_eq!(read_line_raw(&mut white_reader).await.unwrap(), "LOGIN:bob OK");
            let summary = drain_game_summary(&mut black_reader).await;
            drain_game_summary(&mut white_reader).await;
            let game_id = extract_summary_field(&summary, "Game_ID").unwrap();
            send_line(&mut black_writer, "AGREE").await;
            send_line(&mut white_writer, "AGREE").await;
            read_until(&mut black_reader, &format!("START:{game_id}")).await;
            read_until(&mut white_reader, &format!("START:{game_id}")).await;
            send_line(&mut black_writer, "+7776FU").await;
            let spent = read_move(&mut black_reader, "+7776FU").await;
            assert_eq!(read_move(&mut white_reader, "+7776FU").await, spent);

            let mut survivor = if disconnect_black {
                drop(black_reader);
                drop(black_writer);
                white_reader
            } else {
                drop(white_reader);
                drop(white_writer);
                black_reader
            };
            let terminal = read_until(&mut survivor, "#WIN").await;
            assert!(terminal.iter().any(|line| line == "#ABNORMAL"));
            wait_for_no_active_games(&state).await;
            let list = wait_for_file_text(&topdir.join("00LIST")).await;
            assert_eq!(list.lines().filter(|line| line.contains(&game_id)).count(), 1);
            assert!(list.contains("#ABNORMAL"));
            let kifu = wait_for_csa_text(&topdir, &game_id).await;
            let expected = format!("+7776FU,T{spent}");
            assert_eq!(kifu.lines().filter(|line| *line == expected).count(), 1);
            let _ = tokio::fs::remove_dir_all(&topdir).await;
        }
    });
}

#[test]
fn oversized_line_during_grace_aborts_without_recording_a_win() {
    run_local(|| async {
        let (addr, topdir, state) =
            spawn_server_with_reconnect_grace("reconnect_oversized", Duration::from_secs(5)).await;
        let (mut ra, mut wa) = connect(addr).await;
        let (mut rb, mut wb) = connect(addr).await;
        let (game_id, token) =
            establish_match_and_capture_alice_token(&mut ra, &mut wa, &mut rb, &mut wb).await;
        send_line(&mut wa, "+7776FU").await;
        read_move(&mut rb, "+7776FU").await;
        drop(ra);
        drop(wa);
        tokio::time::sleep(Duration::from_millis(100)).await;
        wb.write_all(&vec![b'x'; 64 * 1024 + 1]).await.unwrap();
        let mut byte = [0u8; 1];
        let result = tokio::time::timeout(Duration::from_secs(2), rb.read(&mut byte))
            .await
            .expect("protocol violation must abort before the grace deadline");
        match result {
            Ok(0) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted,
                ) => {}
            other => panic!("expected connection close, got {other:?}"),
        }
        wait_for_no_active_games(&state).await;
        assert!(!topdir.join("00LIST").exists());
        assert!(find_csa_file_recursive(&topdir, &game_id).await.is_none());
        let (mut retry, mut writer) = connect(addr).await;
        send_line(&mut writer, &format!("LOGIN alice+g1+black pw reconnect:{game_id}+{token}"))
            .await;
        assert!(
            read_line_raw(&mut retry)
                .await
                .unwrap()
                .starts_with("LOGIN:incorrect reconnect_")
        );
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}

#[test]
fn white_reconnect_after_first_move_has_consistent_turn_fields() {
    run_local(|| async {
        let (addr, topdir, state) =
            spawn_server_with_reconnect_grace("reconnect_white_turn", Duration::from_secs(5)).await;
        let (mut ra, mut wa) = connect(addr).await;
        let (mut rb, mut wb) = connect(addr).await;
        let (game_id, _, bob_token) =
            establish_match_and_capture_tokens(&mut ra, &mut wa, &mut rb, &mut wb).await;
        drop(rb);
        drop(wb);
        tokio::time::sleep(Duration::from_millis(100)).await;
        send_line(&mut wa, "+7776FU").await;
        read_move(&mut ra, "+7776FU").await;
        let (mut resumed, mut writer) = connect(addr).await;
        send_line(&mut writer, &format!("LOGIN bob+g1+white pw reconnect:{game_id}+{bob_token}"))
            .await;
        assert_eq!(read_line_raw(&mut resumed).await.unwrap(), "LOGIN:bob OK");
        let summary = drain_game_summary(&mut resumed).await;
        assert_eq!(extract_summary_field(&summary, "To_Move").as_deref(), Some("-"));
        let position_end = summary.iter().position(|line| line == "END Position").unwrap();
        assert_eq!(summary[..position_end].last().map(String::as_str), Some("-"));
        let snapshot = read_until(&mut resumed, "END Reconnect_State").await;
        assert_eq!(extract_summary_field(&snapshot, "Current_Turn").as_deref(), Some("-"));
        assert_eq!(extract_summary_field(&snapshot, "Last_Move").as_deref(), Some("+7776FU"));
        send_line(&mut writer, "%TORYO").await;
        read_until(&mut ra, "#WIN").await;
        wait_for_no_active_games(&state).await;
        let _ = tokio::fs::remove_dir_all(&topdir).await;
    });
}
