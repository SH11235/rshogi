//! `tokio::net::TcpStream` を [`rshogi_csa_server::ClientTransport`] として扱うアダプタ。
//!
//! - 受信: `BufReader` で 1 行ずつ読み、末尾の `\n` と 1 個分の `\r` を落として CRLF / LF を吸収する。
//!   LF を除く 64 KiB を超えた行は [`TransportError::Io`] とし、以降の受信も拒否する。
//! - 送信: 末尾に CRLF（`\r\n`）を付与する（CSA 1.2.1 仕様）。
//! - 受信タイムアウトは [`tokio::time::timeout`] で包み、期限切れを
//!   [`TransportError::Timeout`] にマップする。
//! - EOF（相手切断）は [`TransportError::Closed`]、その他の I/O 失敗は
//!   [`TransportError::Io`] に変換する。
//!
//! 行確定前のバッファは接続ごとに保持し、行を返すたびに再利用する。

use std::time::Duration;

use rshogi_csa_server::port::ClientTransport;
use rshogi_csa_server::types::{CsaLine, IpKey};
use rshogi_csa_server::{ServerError, TransportError};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

/// 送信バッファの初期 capacity。通常の CSA 行はこの範囲に収まる。
const SEND_BUF_INIT_CAPACITY: usize = 256;

/// 送信後も保持を許す capacity の上限。巨大な行（長い `%%CHAT` の broadcast 等）で
/// 一時的に伸びた capacity を長寿命接続が持ち続けないよう、超過時は縮める。
const SEND_BUF_MAX_RETAIN: usize = 4096;

// client の行上限と合わせ、1 行で手列を送る SETBUOY も許容する。LF は除き、CR は含む。
pub(crate) const MAX_CSA_LINE_BYTES: usize = 64 * 1024;

/// TCP 接続 1 本分の行 I/O アダプタ。
pub struct TcpTransport {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    peer: IpKey,
    /// 行確定前のバイト列を累積するバッファ。
    ///
    /// `String` ではなく `Vec<u8>` で保持する理由: TCP 分割によって UTF-8 マルチバイトが
    /// 2 チャンクにまたがったときにチャンク単位で `from_utf8` すると誤った `Io` エラーに
    /// 落ちる。改行バイトで 1 行が確定した時点でだけ UTF-8 検証する。
    line_buf: Vec<u8>,
    // 超過した行の残りを別のコマンドとして解釈しない。
    recv_overflowed: bool,
    /// 送信 1 回分（本文 + CRLF）を組み立てるバッファ。
    ///
    /// 本文と CRLF を別々の `write_all` で送ると 2 syscall / 2 セグメントに
    /// 分かれ、受信側が本文だけを先に観測しうる。1 バッファにまとめて
    /// `write_all` 1 回で送るために接続ごとに保持し、使い回す。
    send_buf: Vec<u8>,
}

impl TcpTransport {
    /// `TcpStream` をラップして新しい [`TcpTransport`] を作る。
    ///
    /// `peer` は `stream.peer_addr()?.ip().to_string()` を `IpKey::new` したもの。
    /// レート制限キーなどで使うため、呼び出し側で明示的に組み立てて渡す。
    pub fn new(stream: TcpStream, peer: IpKey) -> Self {
        let (read_half, write_half) = stream.into_split();
        Self {
            reader: BufReader::new(read_half),
            writer: write_half,
            peer,
            line_buf: Vec::with_capacity(256),
            recv_overflowed: false,
            send_buf: Vec::with_capacity(SEND_BUF_INIT_CAPACITY),
        }
    }

    /// [`TcpStream::peer_addr`] の IP 部分を [`IpKey`] にマップするヘルパ。
    ///
    /// `peer_addr()` が失敗した場合（相手が既に切断されている等）は
    /// [`ServerError::Transport`] を返す。
    pub fn peer_key(stream: &TcpStream) -> Result<IpKey, ServerError> {
        let addr = stream.peer_addr().map_err(|e| TransportError::Io(format!("peer_addr: {e}")))?;
        Ok(IpKey::new(addr.ip().to_string()))
    }

    fn take_line(&mut self) -> Result<CsaLine, TransportError> {
        if self.line_buf.last() == Some(&b'\r') {
            self.line_buf.pop();
        }
        let result = std::str::from_utf8(&self.line_buf)
            .map(CsaLine::new)
            .map_err(|e| TransportError::Io(format!("utf8: {e}")));
        self.line_buf.clear();
        result
    }
}

impl ClientTransport for TcpTransport {
    async fn recv_line(&mut self, timeout: Duration) -> Result<CsaLine, TransportError> {
        if self.recv_overflowed {
            return Err(line_too_long());
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let bytes = if self.reader.buffer().is_empty() {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(TransportError::Timeout);
                }
                // fill_buf は cancel-safe。append と consume の間に await を挟まず、
                // キャンセル時にも部分行と未消費バイトの境界を保つ。
                match tokio::time::timeout(deadline - now, self.reader.fill_buf()).await {
                    Ok(Ok(bytes)) => bytes,
                    Ok(Err(e)) => return Err(TransportError::Io(format!("read: {e}"))),
                    Err(_) => return Err(TransportError::Timeout),
                }
            } else {
                // AGREE の期限後 drain は、追加 I/O なしで受信済みの行だけを回収する。
                self.reader.buffer()
            };
            if bytes.is_empty() {
                return if self.line_buf.is_empty() {
                    Err(TransportError::Closed)
                } else {
                    self.take_line()
                };
            }
            let newline = bytes.iter().position(|&byte| byte == b'\n');
            let content_len = newline.unwrap_or(bytes.len());
            if content_len > MAX_CSA_LINE_BYTES - self.line_buf.len() {
                self.line_buf.clear();
                self.recv_overflowed = true;
                return Err(line_too_long());
            }
            self.line_buf.extend_from_slice(&bytes[..content_len]);
            self.reader.consume(content_len + usize::from(newline.is_some()));
            if newline.is_some() {
                return self.take_line();
            }
        }
    }

    async fn send_line(&mut self, line: &CsaLine) -> Result<(), TransportError> {
        // CSA 1.2.1 は CR+LF を要求する。本文 + CRLF を 1 バッファに組んで
        // `write_all` 1 回で送り、アプリ層起因の分割送信を排除する。
        // なお TCP はストリームなので 1 write でも受信側の read が複数回に
        // 分かれることはあり得る（受信側は行確定・期待長まで読む前提）。
        self.send_buf.clear();
        // 巨大な行（%%CHAT broadcast 等）で伸びた capacity を接続に残さない。
        // clear 直後（= 空）に縮めるので、直前送信の内容量に関わらず安全。
        if self.send_buf.capacity() > SEND_BUF_MAX_RETAIN {
            self.send_buf.shrink_to(SEND_BUF_INIT_CAPACITY);
        }
        self.send_buf.extend_from_slice(line.as_str().as_bytes());
        self.send_buf.extend_from_slice(b"\r\n");
        self.writer
            .write_all(&self.send_buf)
            .await
            .map_err(|e| TransportError::Io(format!("write_all: {e}")))?;
        self.writer
            .flush()
            .await
            .map_err(|e| TransportError::Io(format!("flush: {e}")))?;
        Ok(())
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.writer
            .shutdown()
            .await
            .map_err(|e| TransportError::Io(format!("shutdown: {e}")))
    }

    fn peer_id(&self) -> IpKey {
        self.peer.clone()
    }
}

fn line_too_long() -> TransportError {
    TransportError::Io("CSA line exceeds 64 KiB".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    /// ループバックで 1 対の `TcpStream` を張るヘルパ。
    /// サーバー側ストリームを `TcpTransport` にラップして返す。
    async fn loopback_pair() -> (TcpTransport, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client_fut = TcpStream::connect(addr);
        let accept_fut = listener.accept();
        let (client_res, accept_res) = tokio::join!(client_fut, accept_fut);
        let client = client_res.unwrap();
        let (server, _) = accept_res.unwrap();
        let peer = TcpTransport::peer_key(&server).unwrap();
        (TcpTransport::new(server, peer), client)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recv_line_preserves_split_utf8_line_across_zero_timeout() {
        let (mut transport, mut client) = loopback_pair().await;
        client.write_all(b"A\xe3").await.unwrap();
        transport.reader.fill_buf().await.unwrap();
        assert_eq!(transport.recv_line(Duration::ZERO).await.unwrap_err(), TransportError::Timeout,);
        assert_eq!(transport.line_buf, b"A\xe3");
        client.write_all(b"\x81\x82\n").await.unwrap();
        transport.reader.fill_buf().await.unwrap();
        assert_eq!(transport.recv_line(Duration::ZERO).await.unwrap().as_str(), "Aあ");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn recv_line_rejects_overflow_before_newline_or_eof() {
        for ending in [b"".as_slice(), b"\n", b"\r\n", b"tail\nNEXT\n"] {
            let (mut transport, mut client) = loopback_pair().await;
            let mut input = vec![b'x'; MAX_CSA_LINE_BYTES + 1];
            input.extend_from_slice(ending);
            let (sent, received) = tokio::join!(
                client.write_all(&input),
                transport.recv_line(Duration::from_secs(2)),
            );
            sent.unwrap();
            let err = received.unwrap_err();
            assert!(
                matches!(err, TransportError::Io(ref message) if message == "CSA line exceeds 64 KiB")
            );
            assert!(transport.line_buf.is_empty());
            for _ in 0..2 {
                let err = transport.recv_line(Duration::ZERO).await.unwrap_err();
                assert!(
                    matches!(err, TransportError::Io(ref message) if message == "CSA line exceeds 64 KiB")
                );
            }
        }
    }
}
