//! CSA-over-WebSocket transport の疎通テスト。
//!
//! `tungstenite` の sync server を loopback ポートで立て、`CsaTransport` の
//! WebSocket 経路が 1 line = 1 text frame の対応で送受信できることを確認する。
//!
//! `websocket` feature OFF 時はファイル全体を build 対象から外す
//! (`tungstenite` を直接利用しているため、feature OFF では依存が pull されず
//! テスト build が通らない)。

#![cfg(feature = "websocket")]

use std::io::Read;
use std::net::TcpListener;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rshogi_csa_client::event::Event;
use rshogi_csa_client::transport::{ConnectOpts, CsaTransport, TransportTarget};
use tungstenite::{Message, accept};

#[test]
fn drop_transport_closes_socket_and_reader() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (accepted, server_rx) = mpsc::channel();
    let join = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(2))).unwrap();
        accepted.send(accept(stream).unwrap()).unwrap();
    });
    let target = TransportTarget::from_host_port(&format!("ws://127.0.0.1:{port}/"), 0).unwrap();
    let mut transport = CsaTransport::connect(&target, &ConnectOpts::default()).unwrap();
    let mut server = server_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    join.join().unwrap();
    let (tx, rx) = mpsc::channel();
    transport.start_reader_thread(tx).unwrap();
    // 受信イベントで起動を確認した後、サーバーは応答も切断もしない。
    server.send(Message::Text("READY".into())).unwrap();
    assert!(
        matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Event::ServerLine(line) if line == "READY")
    );
    drop(transport);
    assert_eq!(server.get_mut().read(&mut [0; 1]).unwrap(), 0, "下層 TCP が EOF を受信すること");
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(2)).unwrap(),
        Event::ServerDisconnected
    ));
    assert!(
        matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ),
        "reader が送信側を解放すること"
    );
}

/// 1 接続を受け取り、与えた `script` のスクリプトを順次実行する mock WebSocket
/// サーバを別スレッドで起動して、選んだポートと join handle を返す。
fn spawn_mock_ws_server<F>(handler: F) -> (u16, thread::JoinHandle<()>)
where
    F: FnOnce(&mut tungstenite::WebSocket<std::net::TcpStream>) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let join = thread::Builder::new()
        .name("mock-ws-server".to_string())
        .spawn(move || {
            let (stream, _) = listener.accept().expect("mock accept");
            let mut ws = accept(stream).expect("mock ws handshake");
            handler(&mut ws);
            // Close は呼び出し側が自身で投げるので、ここではフレーム close まで実行。
            let _ = ws.close(None);
            let _ = ws.flush();
        })
        .expect("spawn mock");
    (port, join)
}

#[test]
fn ws_transport_splits_multiline_frame_into_lines() {
    // CSA サーバは Game_Summary のように `\n` 区切りの複数行を 1 frame で送る。
    // client 側は frame を行単位に split して 1 行ずつ消費できなければならない。
    let (port, join) = spawn_mock_ws_server(|ws| {
        let _ = ws.read(); // wait for "READY"
        ws.send(Message::Text(
            "BEGIN Game_Summary\nName+:black\nName-:white\nEND Game_Summary\n".into(),
        ))
        .expect("send multiline");
        thread::sleep(Duration::from_millis(50));
    });

    let target =
        TransportTarget::from_host_port(&format!("ws://127.0.0.1:{port}/"), 0).expect("ws target");
    let mut transport = CsaTransport::connect(
        &target,
        &ConnectOpts {
            tcp_keepalive: false,
            unacked_timeout: None,
            ws_origin: Some("http://localhost".to_owned()),
        },
    )
    .expect("connect");

    transport.write_line("READY").expect("write ready");

    let mut received = Vec::new();
    while received.len() < 4 {
        match transport.read_line_blocking(Duration::from_secs(5)) {
            Ok(line) => received.push(line),
            Err(e) => panic!("read failed: {e}"),
        }
    }
    assert_eq!(
        received,
        vec![
            "BEGIN Game_Summary".to_owned(),
            "Name+:black".to_owned(),
            "Name-:white".to_owned(),
            "END Game_Summary".to_owned(),
        ]
    );

    drop(transport);
    join.join().expect("server thread");
}

#[test]
fn ws_transport_reader_thread_splits_multiline_frame() {
    // start_reader_thread 経路でも multi-line frame を 1 行ずつ Event::ServerLine で
    // 配信できる。
    let (port, join) = spawn_mock_ws_server(|ws| {
        let _ = ws.read();
        ws.send(Message::Text("LINE_X\nLINE_Y\nLINE_Z\n".into())).expect("send");
        thread::sleep(Duration::from_millis(50));
    });

    let target =
        TransportTarget::from_host_port(&format!("ws://127.0.0.1:{port}/"), 0).expect("ws target");
    let mut transport = CsaTransport::connect(
        &target,
        &ConnectOpts {
            tcp_keepalive: false,
            unacked_timeout: None,
            ws_origin: Some("http://localhost".to_owned()),
        },
    )
    .expect("connect");
    transport.write_line("READY").expect("write");

    let (tx, rx) = mpsc::channel::<Event>();
    transport.start_reader_thread(tx).expect("reader thread");

    let mut received = Vec::new();
    while received.len() < 3 {
        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Event::ServerLine(s)) => received.push(s),
            Ok(Event::ServerDisconnected) => break,
            Err(e) => panic!("recv timeout: {e:?}"),
        }
    }
    assert_eq!(received, vec!["LINE_X".to_owned(), "LINE_Y".into(), "LINE_Z".into()]);

    drop(transport);
    join.join().expect("server thread");
}
