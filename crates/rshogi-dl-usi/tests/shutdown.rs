#![cfg(feature = "onnx")]

use std::io::{self, BufRead, BufReader, Write};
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
fn disabled_ponder_returns_protocol_error_before_loading_model() -> io::Result<()> {
    let output = run(b"go ponder nodes 8\nquit\n")?;
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        b"info string Error: unsupported go parameter ponder\nbestmove resign\n"
    );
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
fn unsupported_mate_options_preserve_the_protocol_error_line() -> io::Result<()> {
    for name in [
        "PV_Mate_Search_Depth",
        "PV_Mate_Search_Threads",
        "PV_Mate_Search_Nodes",
    ] {
        let output = run(format!("setoption name {name} value 5\nquit\n").as_bytes())?;
        assert!(output.status.success());
        assert_eq!(
            output.stdout,
            format!(
                "info string Error: unsupported option {name}: mate search is unavailable in MCTS\n"
            )
            .as_bytes()
        );
    }
    Ok(())
}

#[test]
fn threads_accepts_one_through_eight_and_its_uct_alias() -> io::Result<()> {
    for name in ["Threads", "UCT_Threads"] {
        for value in [1, 2, 4, 8, 0, 9] {
            let output = run(format!("setoption name {name} value {value}\nquit\n").as_bytes())?;
            assert!(output.status.success(), "{output:?}");
            let expected = if (1..=8).contains(&value) {
                String::new()
            } else {
                format!("info string Error: invalid {name}\n")
            };
            assert_eq!(output.stdout, expected.as_bytes(), "{name}={value}");
        }
    }
    Ok(())
}

#[test]
fn unsupported_reference_names_explain_the_reason_and_keep_serving_commands() -> io::Result<()> {
    let output = run(b"setoption name Mate_Root_Search value 33\nsetoption name DNN_Model8 value model8.onnx\nsetoption name Hash value 16\nquit\n")?;
    assert!(output.status.success());
    assert_eq!(output.stdout, concat!(
        "info string Error: unsupported option Mate_Root_Search: use RootDfpnNodesLimit to limit df-pn by nodes\n",
        "info string Error: unsupported option DNN_Model8: per-GPU settings are unavailable\n",
        "info string Error: unknown option Hash\n",
    ).as_bytes());
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn isready_reloads_model_options_immediately_after_bestmove() -> anyhow::Result<()> {
    let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let model =
        std::env::temp_dir().join(format!("usi-ready-{}-{unique}.onnx", std::process::id()));
    let ini = model.with_added_extension("ini");
    std::fs::write(&model, include_bytes!("fixtures/token-column.onnx"))?;
    std::fs::write(&ini, "Eval_Coef=285")?;
    let result = with_engine(|input, read_until| {
        writeln!(input, "setoption name Device value -1")?;
        writeln!(input, "setoption name ModelFile value {}", model.display())?;
        writeln!(input, "setoption name LoadModelOptions value true\nisready")?;
        anyhow::ensure!(read_until("readyok")? == ["info string Eval_Coef=285", "readyok"]);
        writeln!(input, "go infinite\nisready")?;
        anyhow::ensure!(read_until("readyok")? == ["readyok"]);
        writeln!(input, "stop")?;
        read_until("bestmove ")?;
        writeln!(input, "go nodes 1")?;
        read_until("bestmove ")?;
        std::fs::write(&ini, "Eval_Coef=756")?;
        writeln!(input, "isready")?;
        anyhow::ensure!(read_until("readyok")? == ["info string Eval_Coef=756", "readyok"]);
        writeln!(input, "quit")?;
        Ok(())
    });
    std::fs::remove_file(ini)?;
    std::fs::remove_file(model)?;
    result
}

fn with_engine(
    test: impl FnOnce(
        &mut std::process::ChildStdin,
        &dyn Fn(&str) -> anyhow::Result<Vec<String>>,
    ) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rshogi-dl-usi"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    writeln!(input, "setoption name DfPn_Hash value 1")?;
    let stdout = child.stdout.take().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let read_until = |prefix: &str| -> anyhow::Result<Vec<String>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut lines = Vec::new();
        loop {
            let line =
                receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))??;
            anyhow::ensure!(!line.starts_with("info string Error:"), "{line}");
            anyhow::ensure!(
                prefix == "bestmove " || !line.starts_with("bestmove "),
                "premature {line}"
            );
            let done = line.starts_with(prefix);
            lines.push(line);
            if done {
                return Ok(lines);
            }
        }
    };
    let result = test(&mut input, &read_until)
        .and_then(|()| Ok(wait_for_exit(&mut child, Duration::from_secs(1))?));
    drop(input);
    if result.is_err() {
        let _ = child.kill();
        child.wait()?;
    }
    reader.join().unwrap();
    let status = result?;
    anyhow::ensure!(status.success());
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn quit_exits_with_cpu_inference_slots_and_stdin_open() -> anyhow::Result<()> {
    for (go, response) in [("go nodes 8", "bestmove "), ("go infinite", "info depth ")] {
        with_engine(|input, read| {
            let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/token-column.onnx");
            writeln!(
                input,
                "setoption name Device value -1\nsetoption name ModelFile value {}\nsetoption name Threads value 2\nsetoption name TreeMemoryMB value 16\nsetoption name NNBatchSize value 4\nsetoption name InferenceSlots value 2\nsetoption name PV_Interval value 1\nisready",
                model.display()
            )?;
            read("readyok")?;
            writeln!(input, "{go}")?;
            read(response)?;
            writeln!(input, "quit")?;
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn ponder_hit_stop_and_stochastic_replies_follow_the_usi_position() -> anyhow::Result<()> {
    with_engine(|input, read| {
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/token-column.onnx");
        writeln!(
            input,
            "setoption name USI_Ponder value true\nsetoption name Device value -1\nsetoption name ModelFile value {}\nisready",
            model.display()
        )?;
        read("readyok")?;
        writeln!(input, "go ponder nodes 8 movetime 250\nisready")?;
        read("readyok")?;
        thread::sleep(Duration::from_millis(300));
        writeln!(input, "ponderhit")?;
        let hit = read("bestmove ")?;
        assert!(hit.last().unwrap().starts_with("bestmove "));
        assert!(
            hit.iter()
                .any(|line| line.starts_with("info depth ") && line.contains(" nodes 8 "))
        );
        writeln!(input, "go ponder movetime 1\nisready")?;
        read("readyok")?;
        writeln!(input, "stop")?;
        read("bestmove ")?;

        writeln!(
            input,
            "setoption name USI_Ponder value true\nsetoption name Stochastic_Ponder value true\nsetoption name ReuseSubtree value true\nsetoption name DebugMessage value true\nisready"
        )?;
        read("readyok")?;
        writeln!(input, "setoption name MultiPV value 2\nposition startpos\ngo nodes 128")?;
        read("bestmove ")?;
        writeln!(input, "go nodes 0")?;
        let reused = read("bestmove ")?;
        let lines: Vec<_> = reused.iter().filter(|line| line.contains(" multipv ")).collect();
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.contains(" nodes 0 ") && line.contains(" nps 0 ")));
        writeln!(input, "setoption name MultiPV value 1\nposition startpos\ngo nodes 1")?;
        assert_eq!(read("bestmove ")?.last().unwrap().split_whitespace().count(), 2);
        writeln!(input, "go nodes 512")?;
        let result = read("bestmove ")?;
        assert!(result.last().unwrap().contains(" ponder "));
        let explored: Vec<_> = result
            .iter()
            .filter_map(|s| {
                let mut parts = s.strip_prefix("info string move ")?.split_whitespace();
                let mv = parts.next()?;
                (parts.next()? == "visits" && parts.next()?.parse::<usize>().ok()? > 1)
                    .then_some(mv)
            })
            .collect();
        assert!(explored.len() >= 2);
        let predicted = explored[0];
        let actual = explored[1];
        for hit in [false, true] {
            writeln!(input, "position startpos moves {predicted}\ngo ponder nodes 8\nisready")?;
            read("readyok")?;
            thread::sleep(Duration::from_millis(100));
            let played = if hit {
                writeln!(input, "ponderhit")?;
                predicted
            } else {
                writeln!(input, "stop")?;
                let stopped = read("bestmove ")?;
                let best = stopped.last().unwrap().split_whitespace().nth(1).unwrap();
                rshogi_dl_usi::parse_position(&format!(
                    "position startpos moves {predicted} {best}"
                ))?;
                writeln!(input, "position startpos moves {actual}\ngo nodes 8")?;
                actual
            };
            let result = read("bestmove ")?;
            assert!(
                result.iter().any(|s| s
                    .strip_prefix("info string tree inherited_visits=")
                    .and_then(|s| s.split_whitespace().next())
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_some_and(|n| n > 0)),
                "{result:?}"
            );
            let best = result.last().unwrap().split_whitespace().nth(1).unwrap();
            rshogi_dl_usi::parse_position(&format!("position startpos moves {played} {best}"))?;
            writeln!(input, "position startpos\ngo nodes 512")?;
            read("bestmove ")?;
        }
        writeln!(
            input,
            "setoption name ReuseSubtree value false\nsetoption name PV_Interval value 1\nsetoption name Resign_Threshold value 1000\nisready"
        )?;
        read("readyok")?;
        for hit in [true, false] {
            writeln!(input, "position startpos moves {predicted}\ngo ponder nodes 512")?;
            thread::sleep(Duration::from_millis(300));
            writeln!(input, "isready")?;
            assert_eq!(read("readyok")?, ["readyok"]);
            writeln!(input, "{}", if hit { "ponderhit" } else { "stop" })?;
            let lines = read("bestmove ")?;
            assert_eq!(lines.last().unwrap(), "bestmove resign");
            for pv in lines.iter().filter_map(|line| line.split_once(" pv ").map(|(_, pv)| pv)) {
                rshogi_dl_usi::parse_position(&format!(
                    "position startpos moves {predicted} {pv}"
                ))?;
            }
            if hit {
                assert!(lines.iter().any(|line| {
                    line.strip_prefix("info string tree inherited_visits=")
                        .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
                        .is_some_and(|v| v > 0)
                }));
            } else {
                assert_eq!(lines.len(), 1);
            }
        }
        writeln!(
            input,
            "position sfen +B+N4R+Pl/KBG2g2l/P+P2P+N3/6p2/2p3s2/4S2L1/G8/7p+l/7+pk w G2S4Pr2n6p 1 moves 7e7f\ngo ponder nodes 0\nstop"
        )?;
        assert_eq!(read("bestmove ")?, ["bestmove win"]);
        writeln!(input, "setoption name EnteringKingRule value TryRule\nisready")?;
        read("readyok")?;
        writeln!(
            input,
            "position sfen 9/9/9/9/9/9/9/3k5/K8 b - 1 moves 9i9h\ngo ponder nodes 0\nstop"
        )?;
        assert_eq!(read("bestmove ")?, ["bestmove 6h5i"]);
        writeln!(input, "quit")?;
        Ok(())
    })
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn inference_slots_survive_repeated_go_and_reload_on_option_change() -> anyhow::Result<()> {
    with_engine(|input, read| {
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/token-column.onnx");
        writeln!(
            input,
            "setoption name Device value -1\nsetoption name ModelFile value {}\nsetoption name NNBatchSize value 4\nsetoption name InferenceSlots value 2\nisready",
            model.display()
        )?;
        read("readyok")?;
        let mut previous = None;
        for _ in 0..2 {
            writeln!(input, "go nodes 25")?;
            let lines = read("bestmove ")?;
            assert!(lines.iter().any(|line| line.contains(" nodes 25 ")));
            assert!(lines.iter().any(|line| line.starts_with("info string nn_positions 25 ")));
            if let Some(bestmove) = previous {
                assert_eq!(lines.last().unwrap(), &bestmove);
            }
            previous = lines.into_iter().last();
        }
        for slots in [3, 1] {
            writeln!(input, "setoption name InferenceSlots value {slots}\nisready")?;
            read("readyok")?;
            writeln!(input, "go nodes 25")?;
            let lines = read("bestmove ")?;
            assert!(lines.iter().any(|line| line.contains(" nodes 25 ")));
        }
        writeln!(input, "quit")?;
        Ok(())
    })
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn concurrent_root_mate_and_fixed_visits_on_cpu() -> anyhow::Result<()> {
    for slots in [1, 2] {
        with_engine(|input, read| {
            let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/token-column.onnx");
            writeln!(
                input,
                "setoption name Device value -1\nsetoption name ModelFile value {}\nsetoption name NNBatchSize value 4\nsetoption name InferenceSlots value {slots}\nsetoption name RootMateSearch value false\nisready",
                model.display()
            )?;
            read("readyok")?;
            let fixed = |input: &mut std::process::ChildStdin| -> anyhow::Result<_> {
                writeln!(input, "position startpos\ngo nodes 25")?;
                let lines = read("bestmove ")?;
                let info = lines.iter().find(|line| line.starts_with("info depth ")).unwrap();
                let (visits, _) = info.split_once(" time ").unwrap();
                assert!(visits.ends_with(" nodes 25"), "{info}");
                let (_, pv) = info.split_once(" pv ").unwrap();
                Ok((visits.to_owned(), pv.to_owned(), lines.last().unwrap().clone()))
            };
            let baseline = fixed(input)?;
            writeln!(input, "setoption name RootMateSearch value true\nisready")?;
            read("readyok")?;
            for _ in 0..2 {
                assert_eq!(fixed(input)?, baseline);
            }

            writeln!(input, "position sfen 7Pk/6R2/9/9/9/9/9/9/4K4 b G 1\ngo movetime 2000")?;
            let start = Instant::now();
            let lines = read("bestmove ")?;
            assert!(start.elapsed() < Duration::from_secs(1), "{lines:?}");
            assert!(lines.iter().any(|line| line == "info score mate 1 pv G*1b"), "{lines:?}");
            assert_eq!(lines.last().unwrap(), "bestmove G*1b");
            writeln!(input, "quit")?;
            Ok(())
        })?;
    }
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn shared_tree_stop_ponderhit_and_consecutive_go() -> anyhow::Result<()> {
    for (threads, worker_batches) in [("2", "2"), ("4", "2"), ("2", "1")] {
        with_engine(|input, read| {
            let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/token-column.onnx");
            writeln!(input, "setoption name ModelFile value {}", model.display())?;
            for (name, value) in [
                ("Device", "-1"),
                ("UCT_Threads", threads),
                ("WorkerBatches", worker_batches),
                ("NNBatchSize", "128"),
                ("BatchTreePercent", "0"),
                ("PolicyTemperatureMilli", "1740"),
                ("CpuctMilli", "1440"),
                ("CpuctLogBase", "28288"),
                ("CpuctLogFactorMilli", "1000"),
                ("CpuctLogAddOne", "true"),
                ("RootHasOwnCpuct", "true"),
                ("RootCpuctMilli", "1160"),
                ("RootCpuctLogBase", "25617"),
                ("RootCpuctLogFactorMilli", "1000"),
                ("RootCpuctLogAddOne", "true"),
                ("FpuMode", "Cumulative"),
                ("FpuReductionMilli", "270"),
                ("RootFpuReductionMilli", "0"),
                ("OutgoingVisitStats", "true"),
                ("VirtualLoss", "true"),
                ("DiscardPendingLeafCollisions", "true"),
                ("GenerateAllLegalMoves", "false"),
                ("HistoryWindowRepetition", "true"),
                ("DrawValueMode", "Mover"),
                ("MaxMovesToDraw", "0"),
                ("PropagateOutcomeBounds", "true"),
                ("ReuseSubtree", "true"),
                ("MovePathSubtreeReuse", "true"),
                ("ReuseSubtreeMaxNodes", "0"),
                ("TreeMemoryMB", "1024"),
                ("NNCacheStorage", "FullPolicy"),
                ("NNCacheMiB", "951"),
                ("LeafMatePlies", "5"),
                ("LeafDfpnNodesLimit", "0"),
                ("RootMateSearch", "true"),
                ("RootDfpnNodesLimit", "2097152"),
                ("ScoreFromBestMove", "true"),
                ("Eval_Coef", "756"),
                ("Resign_Threshold", "10"),
                ("InferenceSlots", "2"),
                ("DfPn_Hash", "2048"),
                ("PV_Interval", "20"),
                ("USI_Ponder", "true"),
            ] {
                writeln!(input, "setoption name {name} value {value}")?;
            }
            writeln!(input, "isready")?;
            let lines = read("readyok")?;
            assert!(lines.iter().all(|line| !line.contains("Error")), "{lines:?}");
            writeln!(input, "position startpos\ngo infinite")?;
            let progress = read("info depth ")?;
            assert!(progress.iter().all(|line| !line.starts_with("bestmove ")), "{progress:?}");
            writeln!(input, "isready")?;
            assert_eq!(read("readyok")?, ["readyok"]);
            writeln!(input, "stop")?;
            read("bestmove ")?;

            writeln!(input, "go ponder nodes 53 movetime 500\nisready")?;
            read("readyok")?;
            thread::sleep(Duration::from_millis(50));
            writeln!(input, "ponderhit")?;
            let lines = read("bestmove ")?;
            assert!(lines.iter().any(|line| line.contains(" nodes 53 ")), "{lines:?}");

            for visits in [1, 129, 5] {
                writeln!(input, "go nodes {visits}")?;
                let lines = read("bestmove ")?;
                assert!(
                    lines.iter().any(|line| line.contains(&format!(" nodes {visits} "))),
                    "{lines:?}"
                );
            }
            writeln!(input, "go ponder btime 0 wtime 0 byoyomi 500")?;
            let progress = read("info depth ")?;
            assert!(progress.iter().all(|line| !line.starts_with("bestmove ")), "{progress:?}");
            writeln!(input, "ponderhit")?;
            read("bestmove ")?;

            writeln!(input, "go btime 0 wtime 0 byoyomi 500")?;
            let lines = read("bestmove ")?;
            assert!(lines.iter().any(|line| line.starts_with("info depth ")), "{lines:?}");
            writeln!(input, "quit")?;
            Ok(())
        })?;
    }
    Ok(())
}
