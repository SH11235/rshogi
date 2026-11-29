#![cfg(feature = "onnx")]

use std::io::{self, Write};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn run(input: &[u8]) -> io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rshogi-dl-usi"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let result = (|| {
        child.stdin.take().expect("piped stdin").write_all(input)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait()?.is_none() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "USI shutdown timed out"));
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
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
        assert!(String::from_utf8_lossy(&output.stdout).contains(concat!(
            "option name MultiPV type spin default 1 min 1 max 600\n",
            "option name DebugMessage type check default false\n",
            "option name Resign_Threshold type spin default 0 min 0 max 1000\n"
        )));
        assert!(output.stderr.is_empty(), "{:?}", output.stderr);
    }
    Ok(())
}

#[test]
fn invalid_stdin_exits_with_error() -> io::Result<()> {
    let output = run(&[0xff, b'\n'])?;
    assert_eq!(output.status.code(), Some(1));
    assert!(!output.stderr.is_empty());
    Ok(())
}

#[test]
fn threads_accepts_only_literal_one() -> io::Result<()> {
    for (value, expected) in [
        ("1", ""),
        ("+1", "info string Error: only one search worker is supported\n"),
        ("01", "info string Error: only one search worker is supported\n"),
        ("2", "info string Error: only one search worker is supported\n"),
    ] {
        let output = run(format!("setoption name Threads value {value}\nquit\n").as_bytes())?;
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, expected.as_bytes(), "{value}");
    }
    Ok(())
}

#[test]
fn unsupported_reference_names_explain_the_reason_and_keep_serving_commands() -> io::Result<()> {
    let output = run(b"setoption name Mate_Root_Search value 33\nsetoption name DNN_Model8 value model8.onnx\nsetoption name Hash value 16\nquit\n")?;
    assert!(output.status.success());
    assert_eq!(output.stdout, concat!(
        "info string Error: unsupported option Mate_Root_Search: df-pn limits nodes and time, not depth\n",
        "info string Error: unsupported option DNN_Model8: per-GPU settings are unavailable\n",
        "info string Error: unknown option Hash\n",
    ).as_bytes());
    Ok(())
}
