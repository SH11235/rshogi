//! サーバーが `rate_limited retry_after=<sec>` で login を拒んだとき、`login` のエラー文を経ても
//! 再試行までの待ち時間が `<sec>` 以上になることを mock CSA TCP サーバで確かめる。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use rshogi_csa_client::protocol::{CsaConnection, compute_effective_retry_delay};

/// 1 接続を受け取り、与えた `handler` を別スレッドで実行する mock CSA TCP サーバ。
/// `csa_reconnect_protocol.rs` と同じ pattern。
fn spawn_mock_tcp_server<F>(handler: F) -> u16
where
    F: FnOnce(&mut BufReader<std::net::TcpStream>, &mut std::net::TcpStream) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::Builder::new()
        .name("mock-csa-rate-limit".to_string())
        .spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
            stream.set_write_timeout(Some(Duration::from_secs(5))).ok();
            let mut writer = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(stream);
            handler(&mut reader, &mut writer);
        })
        .expect("spawn");
    port
}

fn read_line(reader: &mut BufReader<std::net::TcpStream>) -> String {
    let mut buf = String::new();
    reader.read_line(&mut buf).expect("read line");
    buf.trim_end_matches(['\r', '\n']).to_owned()
}

fn write_lines(writer: &mut std::net::TcpStream, lines: &[&str]) {
    for line in lines {
        writeln!(writer, "{}", line).expect("write line");
    }
    writer.flush().expect("flush");
}

#[test]
fn login_rate_limited_effective_delay_respects_retry_after() {
    // バックオフ 1s だが server が retry_after=5 を要求 → 次 sleep は 5s 以上。
    let port = spawn_mock_tcp_server(|reader, writer| {
        let _ = read_line(reader);
        write_lines(writer, &["LOGIN:incorrect rate_limited retry_after=5"]);
    });

    let mut conn = CsaConnection::connect("127.0.0.1", port, false).expect("connect");
    let err = conn.login("alice", "pw").expect_err("expected rate_limited");
    let actual = compute_effective_retry_delay(&err.to_string(), Duration::from_secs(1));

    assert_eq!(actual, Duration::from_secs(5));
}
