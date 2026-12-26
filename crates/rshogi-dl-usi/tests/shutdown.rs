#![cfg(feature = "onnx")]

use std::io::{self, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn wait_for_exit(child: &mut Child, timeout: Duration) -> io::Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "USI shutdown timed out"));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn run(input: &[u8]) -> io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rshogi-dl-usi"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = (|| {
        child.stdin.take().expect("piped stdin").write_all(input)?;
        wait_for_exit(&mut child, Duration::from_secs(10))
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result?;
    child.wait_with_output()
}

#[test]
fn quit_and_eof_flush_handshake_and_exit_successfully() -> io::Result<()> {
    for input in [b"usi\nquit\n".as_slice(), b"usi\n".as_slice()] {
        let output = run(input)?;
        assert!(output.status.success(), "{:?}", output);
        assert!(output.stdout.ends_with(b"usiok\n"));
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    }
    Ok(())
}
