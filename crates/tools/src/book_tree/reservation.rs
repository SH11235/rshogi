use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Reservations {
    address: Option<SocketAddr>,
    active: HashMap<usize, String>,
    deferred: HashMap<String, Instant>,
    finished: Vec<(String, bool)>,
    renew: Option<Instant>,
    offline: Option<Instant>,
    remaining: usize,
    started: Option<Instant>,
}

impl Reservations {
    pub fn open() -> anyhow::Result<Self> {
        let address = std::env::var_os("BOOK_TREE_RESERVATIONS")
            .map(|v| v.to_string_lossy().parse())
            .transpose()?;
        Ok(Self {
            address,
            ..Self::default()
        })
    }

    fn request(&mut self, request: Value) -> Option<Value> {
        let address = self.address?;
        if self.offline.is_some_and(|t| Instant::now() < t) {
            return None;
        }
        let call = || -> anyhow::Result<Value> {
            let timeout = Duration::from_millis(150);
            let mut stream = TcpStream::connect_timeout(&address, timeout)?;
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            writeln!(stream, "{request}")?;
            let start = Instant::now();
            let mut data = Vec::new();
            while data.len() < 256 && start.elapsed() < timeout {
                let mut bytes = [0; 256];
                let n = stream.read(&mut bytes)?;
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&bytes[..n]);
                if data.contains(&b'\n') {
                    break;
                }
            }
            Ok(serde_json::from_slice(&data)?)
        };
        match call() {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("予約先に接続できないため単独で探索します: {e}");
                self.offline = Some(Instant::now() + Duration::from_secs(10));
                None
            }
        }
    }

    pub fn tick(&mut self) {
        self.remaining = 16;
        let now = Instant::now();
        self.started = None;
        let renew = !self.active.is_empty() && self.renew.is_none_or(|t| t <= now);
        if renew || !self.finished.is_empty() {
            let leases: Vec<_> = self.active.values().collect();
            if self
                .request(json!({"renew":leases,"finish":self.finished}))
                .is_some_and(|r| r["ok"] == true)
            {
                self.finished.clear();
                self.renew = Some(now + Duration::from_secs(30));
            }
        }
    }

    pub fn close(&mut self) {
        self.finished.extend(self.active.drain().map(|(_, token)| (token, false)));
        self.tick();
    }

    pub fn filter<T>(&mut self, queue: &mut Vec<(String, T, u32)>) {
        if self.deferred.is_empty() {
            return;
        }
        let now = Instant::now();
        // 再試行で列の先頭を占め続けると、未確認の局面まで届かない。
        queue.retain(|(key, _, _)| !self.waiting(key));
        queue.sort_by_key(|(key, _, _)| self.retry(key));
        self.deferred
            .retain(|_, t| now.saturating_duration_since(*t) < Duration::from_secs(600));
    }

    pub fn retry(&self, key: &str) -> Option<Instant> {
        self.deferred.get(key).copied()
    }

    pub fn waiting(&self, key: &str) -> bool {
        self.deferred.get(key).is_some_and(|until| Instant::now() < *until)
    }

    pub fn exhausted(&self) -> bool {
        self.address.is_some()
            && (self.remaining == 0
                || self.started.is_some_and(|start| start.elapsed() >= Duration::from_millis(50)))
    }

    pub fn claim(
        &mut self,
        id: usize,
        key: &str,
        nodes: u64,
        multipv: usize,
        exact: Option<&str>,
    ) -> bool {
        if self.address.is_none() {
            return true;
        }
        self.started.get_or_insert_with(Instant::now);
        self.deferred.remove(key);
        self.remaining -= 1;
        let answer = self.request(json!({"key":key,"nodes":nodes,"multipv":multipv,"exact":exact}));
        if let Some(token) = answer.as_ref().and_then(|v| v["lease"].as_str()) {
            self.active.insert(id, token.to_owned());
        } else if answer.is_some_and(|v| v["busy"] == true) {
            self.deferred.insert(key.to_owned(), Instant::now() + Duration::from_secs(5));
            return false;
        }
        true
    }

    pub fn finish(&mut self, id: usize, success: bool) {
        if let Some(token) = self.active.remove(&id) {
            self.finished.push((token, success));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn untried_positions_precede_expired_deferrals() {
        let mut client = Reservations::default();
        let mut queue = Vec::new();
        for i in 0..1000 {
            client.deferred.insert(i.to_string(), Instant::now());
            queue.push((i.to_string(), 1, 0));
        }
        queue.push(("free".into(), 1, 0));
        client.filter(&mut queue);
        assert_eq!(queue[0].0, "free");
    }

    #[test]
    fn defers_only_busy_positions_and_returns_owned_tokens() {
        let socket = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = Reservations {
            address: Some(socket.local_addr().unwrap()),
            ..Default::default()
        };
        let server = std::thread::spawn(move || {
            for response in [
                json!({"busy":true}),
                json!({"lease":"abc"}),
                json!({"ok":true}),
            ] {
                let (mut stream, _) = socket.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&stream).read_line(&mut line).unwrap();
                let req: Value = serde_json::from_str(&line).unwrap();
                if response["ok"] == true {
                    assert_eq!(req["finish"], json!([["abc", true]]));
                } else {
                    assert_eq!(req["exact"], "fp");
                }
                writeln!(stream, "{response}").unwrap();
            }
        });
        client.tick();
        assert!(!client.claim(0, "a", 100, 3, Some("fp")));
        assert!(client.waiting("a"));
        assert!(client.claim(0, "b", 100, 3, Some("fp")));
        client.finish(0, true);
        client.tick();
        server.join().unwrap();
        assert!(client.claim(0, "a", 100, 3, None));
    }
}
