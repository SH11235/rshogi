//! `go declaration` (入玉宣言探索) と対局中の宣言探索の USI 応答

use std::time::Duration;

use super::go_mate::Engine;

const ONE_STEP: &str = "+P+P+P+P+P+P+P+P+P/+P8/9/4K4/9/9/9/9/4k4 b 2R2B 1";
const HIRATE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";

fn answer(engine: &mut Engine) -> String {
    engine.wait_for(|line| line.starts_with("declaration "), Duration::from_secs(20))
}

fn assert_no_more_answers(engine: &mut Engine) {
    engine.send("isready");
    let line = engine.wait_for(
        |line| line == "readyok" || line.starts_with("declaration "),
        Duration::from_secs(5),
    );
    assert_eq!(line, "readyok");
}

#[test]
fn answers_with_a_verified_line() {
    let mut engine = Engine::start();
    engine.send("setoption name DeclarationHashMB value 8\nisready");
    engine.send(&format!("position sfen {ONE_STEP}\ngo declaration 10000"));
    let line = answer(&mut engine);
    let moves: Vec<&str> = line.split_whitespace().skip(1).collect();
    assert_eq!(moves.len(), 3, "{line}");
    assert_eq!(moves[2], "win");
    assert_no_more_answers(&mut engine);
}

#[test]
fn unsupported_rule() {
    let mut engine = Engine::start();
    engine.send("setoption name EnteringKingRule value TryRule\nisready");
    engine.send(&format!("position sfen {ONE_STEP}\ngo declaration 10000"));
    assert_eq!(answer(&mut engine), "declaration notimplemented");
}

#[test]
fn ends_at_the_limit_or_after_the_candidates_run_out() {
    let mut engine = Engine::start();
    engine.send("setoption name DeclarationHashMB value 8\nisready");
    engine.send(&format!("position sfen {HIRATE}\ngo declaration 300"));
    let line = answer(&mut engine);
    assert!(
        matches!(line.as_str(), "declaration timeout" | "declaration notfound"),
        "{line}"
    );
    assert_no_more_answers(&mut engine);
}

#[test]
fn new_go_cancels_without_output() {
    let mut engine = Engine::start();
    engine.send("setoption name DeclarationHashMB value 8\nisready");
    engine.send(&format!("position sfen {HIRATE}\ngo declaration infinite"));
    engine.send(&format!("position sfen {ONE_STEP}\ngo declaration 10000"));
    assert!(answer(&mut engine).ends_with(" win"));
    assert_no_more_answers(&mut engine);
}

#[test]
fn game_search_returns_a_proven_move() {
    let mut engine = Engine::start();
    engine.send(
        "setoption name DeclarationHashMB value 8\nsetoption name Threads value 2\n\
         setoption name GameDeclarationThreads value 1\n\
         setoption name MinimumThinkingTime value 1000\nisready\nusinewgame",
    );
    let near = "+P+P+P+P1+P+P+P+P/4K4/9/9/9/9/9/9/4k4 b R2B4G5Pr 1";
    engine.send(&format!("position sfen {near}\ngo byoyomi 1000"));
    // 最初の手は前の読みの値が無いので起動しない。
    let first = engine.wait_for(
        |line| line.starts_with("bestmove") || line.contains("game declaration"),
        Duration::from_secs(20),
    );
    assert!(first.starts_with("bestmove"), "{first}");
    engine.send(&format!("position sfen {near}\ngo byoyomi 5000"));
    let verified = engine.wait_for(
        |line| line.starts_with("bestmove") || line.contains("game declaration verified"),
        Duration::from_secs(20),
    );
    let mv = verified
        .strip_prefix("info string game declaration verified: ")
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("{verified}"))
        .to_string();
    let bestmove = engine.wait_for(|line| line.starts_with("bestmove"), Duration::from_secs(5));
    assert_eq!(bestmove.split_whitespace().nth(1), Some(mv.as_str()));
}

#[test]
fn missing_dedicated_network_fails_isready() {
    let output = assert_cmd::Command::new(assert_cmd::cargo::cargo_bin!("rshogi-usi"))
        .write_stdin(
            "usi\nsetoption name MaterialLevel value 9\n\
             setoption name DeclarationEvalFile value missing-declaration-net.bin\nisready\n",
        )
        .timeout(Duration::from_secs(20))
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stdout).contains("readyok"));
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing-declaration-net.bin"));
}
