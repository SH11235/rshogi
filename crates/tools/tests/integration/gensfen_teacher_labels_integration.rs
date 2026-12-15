#[cfg(unix)]
mod unix {
    use std::fmt::Write as _;
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};

    use serde_json::Value;
    use tempfile::TempDir;
    use tools::packed_sfen::PackedSfenValue;

    const BIN: &str = env!("CARGO_BIN_EXE_gensfen");

    struct RunResult {
        _dir: TempDir,
        output: Output,
        out_dir: PathBuf,
    }

    fn write_sequence_engine(path: &Path, bestmoves: &[&str], hang: bool) {
        let mut script = String::from(
            "#!/bin/sh\ngo_count=0\nwhile IFS= read -r line; do\n  case \"$line\" in\n    usi) printf 'id name gensfen-worker-test\\nusiok\\n' ;;\n    isready) printf 'readyok\\n' ;;\n",
        );
        script
            .push_str("    go*)\n      printf '%s\\n' \"$line\" >> \"$0.go.log\"\n      go_count=$((go_count + 1))\n      case \"$go_count\" in\n");
        // `7g7f@3500` のように `@` の後ろで探索の値 (cp) を指定できる。
        for (index, entry) in bestmoves.iter().enumerate() {
            let (bestmove, score) = match entry.split_once('@') {
                Some((bestmove, score)) => (bestmove, score.parse::<i32>().unwrap()),
                None if *entry == "win" => (*entry, -300),
                None => (*entry, 0),
            };
            writeln!(
                script,
                "        {}) printf 'info score cp {}\\nbestmove {}\\n' ;;",
                index + 1,
                score,
                bestmove
            )
            .unwrap();
        }
        if hang {
            script.push_str("        *) : ;;\n");
        } else {
            script.push_str("        *) printf 'bestmove none\\n' ;;\n");
        }
        script
            .push_str("      esac\n      ;;\n    stop) : ;;\n    quit) exit 0 ;;\n  esac\ndone\n");
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
    }

    fn run_gensfen(
        name: &str,
        bestmoves: &[&str],
        hang: bool,
        max_moves: u32,
        sfen: Option<&str>,
        extra_args: &[&str],
    ) -> RunResult {
        run_gensfen_config(name, bestmoves, hang, max_moves, sfen, 1, 0, extra_args)
    }

    fn run_gensfen_config(
        name: &str,
        bestmoves: &[&str],
        hang: bool,
        max_moves: u32,
        sfen: Option<&str>,
        games: u32,
        dedup_hash_size: usize,
        extra_args: &[&str],
    ) -> RunResult {
        let dir = TempDir::new().unwrap();
        let engine = dir.path().join(format!("{name}-engine.sh"));
        let out_dir = dir.path().join("out");
        write_sequence_engine(&engine, bestmoves, hang);
        let max_moves = max_moves.to_string();
        let games = games.to_string();
        let dedup_hash_size = dedup_hash_size.to_string();

        let mut command = Command::new(BIN);
        command.args([
            "--native=false",
            "--engine-path",
            engine.to_str().unwrap(),
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--games",
            &games,
            "--max-moves",
            &max_moves,
            "--hash-mb",
            "1",
            "--dedup-hash-size",
            &dedup_hash_size,
            "--startpos-no-repeat=false",
            "--skip-in-check=false",
        ]);
        if let Some(sfen) = sfen {
            command.args(["--sfen", sfen]);
        }
        command.args(extra_args);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "stdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        RunResult {
            _dir: dir,
            output,
            out_dir,
        }
    }

    fn result_json(run: &RunResult) -> Value {
        let jsonl = std::fs::read_to_string(run.out_dir.join("gensfen.jsonl")).unwrap();
        jsonl
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|line| line["type"] == "result")
            .unwrap()
    }

    fn psv_records(run: &RunResult) -> Vec<PackedSfenValue> {
        let bytes = std::fs::read(run.out_dir.join("gensfen.psv")).unwrap();
        assert_eq!(bytes.len() % PackedSfenValue::SIZE, 0);
        bytes
            .as_chunks::<{ PackedSfenValue::SIZE }>()
            .0
            .iter()
            .map(|record| PackedSfenValue::from_bytes(record).unwrap())
            .collect()
    }

    fn assert_result(run: &RunResult, outcome: &str, reason: &str, adopted: bool) {
        let result = result_json(run);
        assert_eq!(result["outcome"], outcome);
        assert_eq!(result["reason"], reason);
        assert_eq!(result["adopted"], adopted);
    }

    #[test]
    fn timeout_discards_whole_game() {
        // gensfen は実時間で `byoyomi + margin` を超えた応答を timeout と裁定する。
        // margin が数 ms だと、CI の並列実行で 1 手目の通常応答が遅れただけで
        // timeout 扱いになり落ちるため、通常応答側に約 1 秒の余裕を持たせる
        // （無応答の確定には `byoyomi + 2 * margin` ≒ 2 秒かかる）。
        let run = run_gensfen(
            "timeout",
            &["7g7f"],
            true,
            8,
            None,
            &["--byoyomi", "1", "--timeout-margin-ms", "1000"],
        );

        assert_result(&run, "black_win", "timeout", false);
        assert!(psv_records(&run).is_empty());
        let stdout = String::from_utf8_lossy(&run.output.stdout);
        assert!(stdout.contains("timeout=1"));
        assert!(stdout.contains("1 collected positions discarded at game end"));
    }

    #[test]
    fn illegal_normal_move_discards_whole_game() {
        let run = run_gensfen("illegal", &["7g7f", "garbage"], false, 8, None, &[]);

        assert_result(&run, "black_win", "illegal_move", false);
        assert!(psv_records(&run).is_empty());
        assert!(
            String::from_utf8_lossy(&run.output.stdout)
                .contains("1 collected positions discarded at game end")
        );
    }

    #[test]
    fn bestmove_none_with_legal_moves_is_no_bestmove() {
        let run = run_gensfen("none", &["7g7f", "none"], false, 8, None, &[]);

        assert_result(&run, "black_win", "no_bestmove", false);
        assert!(psv_records(&run).is_empty());
        let stdout = String::from_utf8_lossy(&run.output.stdout);
        assert!(stdout.contains("no_bestmove=1"));
        assert!(stdout.contains("1 collected positions discarded at game end"));
    }

    #[test]
    fn abnormal_games_do_not_dedup_positions_from_following_normal_games() {
        // timeout 経由の破棄も同じ `TrainingDisposition` を通るが、実時間依存で
        // 不安定になるためここでは実時間に依存しない異常終局だけを扱う。
        for (name, abnormal_move) in [
            ("illegal-then-normal", "garbage"),
            ("none-then-normal", "none"),
        ] {
            let run = run_gensfen_config(
                name,
                &["7g7f", abnormal_move, "7g7f", "3c3d"],
                false,
                2,
                None,
                2,
                1024,
                &[],
            );

            assert_eq!(psv_records(&run).len(), 2, "{name}");
            assert!(
                !String::from_utf8_lossy(&run.output.stderr).contains("dedup_hits="),
                "{name}: {}",
                String::from_utf8_lossy(&run.output.stderr)
            );
        }
    }

    #[test]
    fn max_moves_adopts_draw_label() {
        let run = run_gensfen("max-moves", &["7g7f"], false, 1, None, &[]);
        let records = psv_records(&run);

        assert_result(&run, "draw", "max_moves", true);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].game_result, 0);
        assert!(!String::from_utf8_lossy(&run.output.stdout).contains("Discarded abnormal games"));
    }

    #[test]
    fn normal_repetition_adopts_all_positions_as_draw() {
        let cycle = ["5i4i", "5a4a", "4i5i", "4a5a"];
        let bestmoves: Vec<&str> = cycle.into_iter().cycle().take(12).collect();
        let run = run_gensfen(
            "sennichite",
            &bestmoves,
            false,
            20,
            Some("4k4/9/9/9/9/9/9/9/4K4 b - 1"),
            &[],
        );
        let records = psv_records(&run);

        assert_result(&run, "draw", "sennichite", true);
        assert_eq!(records.len(), 12);
        assert!(records.iter().all(|record| record.game_result == 0));
    }

    #[test]
    fn long_period_repetition_adopts_all_positions_as_draw() {
        let cycle = [
            "5i4i", "5a4a", "4i3i", "4a3a", "3i3h", "3a3b", "3h3g", "3b3c", "3g4g", "3c4c", "4g5g",
            "4c5c", "5g6g", "5c6c", "6g6h", "6c6b", "6h6i", "6b6a", "6i5i", "6a5a",
        ];
        let bestmoves: Vec<&str> = cycle.into_iter().cycle().take(60).collect();
        let run = run_gensfen(
            "long-sennichite",
            &bestmoves,
            false,
            80,
            Some("4k4/9/9/9/9/9/9/9/4K4 b - 1"),
            &[],
        );
        let records = psv_records(&run);

        assert_result(&run, "draw", "sennichite", true);
        assert_eq!(records.len(), 60);
        assert!(records.iter().all(|record| record.game_result == 0));
    }

    #[test]
    fn perpetual_check_adopts_loser_and_winner_labels() {
        let cycle = ["5a4a", "5b4b", "4a5a", "4b5b"];
        let bestmoves: Vec<&str> = cycle.into_iter().cycle().take(12).collect();
        let run = run_gensfen(
            "perpetual-check",
            &bestmoves,
            false,
            20,
            Some("4k4/4R4/9/9/9/9/9/9/K8 w - 1"),
            &[],
        );
        let records = psv_records(&run);

        assert_result(&run, "white_win", "perpetual_check", true);
        assert_eq!(records.len(), 12);
        let expected: Vec<i8> = [1, -1].into_iter().cycle().take(12).collect();
        assert_eq!(records.iter().map(|record| record.game_result).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn valid_declaration_win_records_terminal_position() {
        let run = run_gensfen(
            "declaration-win",
            &["win"],
            false,
            8,
            Some("KGG6/SS7/PPPPPP3/9/9/9/2pppppp1/1ss1gg1nl/4k2nl b 2R2B3p 1"),
            &[],
        );
        let records = psv_records(&run);

        assert_result(&run, "black_win", "win", true);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].score, 10000);
        assert_eq!(records[0].move16, 0);
        assert_eq!(records[0].game_result, 1);
    }

    #[test]
    fn declaration_win_worker_path_uses_shared_dedup() {
        let run = run_gensfen_config(
            "declaration-win-dedup",
            &["win", "win"],
            false,
            8,
            Some("KGG6/SS7/PPPPPP3/9/9/9/2pppppp1/1ss1gg1nl/4k2nl b 2R2B3p 1"),
            2,
            8,
            &[],
        );

        assert_eq!(psv_records(&run).len(), 1);
        assert!(String::from_utf8_lossy(&run.output.stderr).contains("dedup_hits=1"));
        assert!(
            String::from_utf8_lossy(&run.output.stdout)
                .contains("Declaration-win terminals skipped by dedup: 1 games")
        );
    }

    #[test]
    fn entering_king_rules_without_pseudo_win_are_accepted() {
        for rule in ["NoEnteringKing", "TryRule"] {
            let option = format!("EnteringKingRule={rule}");
            let run = run_gensfen(rule, &["7g7f"], false, 1, None, &["--usi-option", &option]);
            assert_result(&run, "draw", "max_moves", true);
        }
    }

    #[test]
    fn try_rule_declaration_is_played_as_the_returned_king_move() {
        let run = run_gensfen(
            "try-rule-move",
            &["6a5a"],
            false,
            1,
            Some("3K5/9/9/9/9/9/9/9/4k4 b 2r2b4g4s4n4l18p 1"),
            &["--usi-option", "EnteringKingRule=TryRule"],
        );
        let records = psv_records(&run);

        assert_result(&run, "black_win", "win", true);
        assert_eq!(records.len(), 1);
        assert_ne!(records[0].move16, 0);
        assert_eq!(records[0].game_result, 1);
    }

    #[test]
    fn invalid_usi_bestmove_win_discards_whole_game() {
        let run = run_gensfen("invalid-win", &["win"], false, 8, None, &[]);

        assert_result(&run, "white_win", "illegal_move", false);
        assert!(psv_records(&run).is_empty());
    }

    #[test]
    fn unexpected_win_with_non_pseudo_win_rules_is_reported_as_illegal_move() {
        for rule in ["NoEnteringKing", "TryRule"] {
            let option = format!("EnteringKingRule={rule}");
            let run = run_gensfen(
                &format!("unexpected-win-{rule}"),
                &["win"],
                false,
                8,
                None,
                &["--usi-option", &option],
            );
            assert_result(&run, "white_win", "illegal_move", false);
            assert!(psv_records(&run).is_empty());
        }
    }

    #[test]
    fn eval_limit_ends_game_without_recording_the_triggering_position() {
        let run = run_gensfen(
            "eval-limit",
            &["7g7f@0", "3c3d@-3500", "2g2f@3500", "8c8d@0"],
            false,
            8,
            None,
            &[
                "--nodes",
                "1",
                "--eval-limit",
                "3000",
                "--eval-limit-plies",
                "2",
            ],
        );

        assert_result(&run, "black_win", "eval_limit", true);
        assert_eq!(result_json(&run)["plies"], 3);
        let records = psv_records(&run);
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].score, -3500);
        assert_eq!(records[1].game_result, -1);
    }

    #[test]
    fn eval_limit_requires_the_same_side_to_lead_in_a_row() {
        let run = run_gensfen(
            "eval-limit-flip",
            &["7g7f@3500", "3c3d@3500", "2g2f@0", "8c8d@0"],
            false,
            2,
            None,
            &[
                "--nodes",
                "1",
                "--eval-limit",
                "3000",
                "--eval-limit-plies",
                "2",
            ],
        );

        assert_result(&run, "draw", "max_moves", true);
        assert_eq!(psv_records(&run).len(), 2);
    }

    fn go_nodes(run: &RunResult, name: &str) -> Vec<u64> {
        let log = run.out_dir.parent().unwrap().join(format!("{name}-engine.sh.go.log"));
        std::fs::read_to_string(log)
            .unwrap()
            .lines()
            .map(|line| {
                let mut words = line.split_whitespace();
                words.find(|word| *word == "nodes").unwrap();
                words.next().unwrap().parse().unwrap()
            })
            .collect()
    }

    #[test]
    fn nodes_max_draws_reproducible_nodes_within_range() {
        let moves = ["7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e"];
        let args = [
            "--nodes",
            "10",
            "--nodes-max",
            "1000",
            "--shuffle-seed",
            "5",
        ];
        let first = run_gensfen("nodes-max", &moves, false, 6, None, &args);
        let second = run_gensfen("nodes-max", &moves, false, 6, None, &args);

        let nodes = go_nodes(&first, "nodes-max");
        assert_eq!(nodes.len(), 6);
        assert!(nodes.iter().all(|nodes| (10..=1000).contains(nodes)), "{nodes:?}");
        assert!(nodes.iter().any(|&n| n != nodes[0]), "{nodes:?}");
        assert_eq!(go_nodes(&second, "nodes-max"), nodes);

        let fixed = run_gensfen("nodes-fixed", &moves, false, 6, None, &["--nodes", "10"]);
        assert_eq!(go_nodes(&fixed, "nodes-fixed"), vec![10; 6]);
    }

    #[test]
    fn random_move_eval_limit_rejects_games_that_leave_the_opening_lopsided() {
        // 乱択の 1 手は seed で決まる。台本の 3 手目 (2g2f) と同じ手を引かない seed に固定する。
        let random_first = [
            "--shuffle-seed",
            "1",
            "--nodes",
            "1",
            "--random-move-count",
            "1",
            "--random-move-min-ply",
            "1",
            "--random-move-max-ply",
            "1",
        ];
        let rejected = run_gensfen(
            "random-eval-reject",
            &["3c3d@5000", "2g2f@0"],
            false,
            4,
            None,
            &[&random_first[..], &["--random-move-eval-limit", "3000"]].concat(),
        );
        let result = result_json(&rejected);
        assert_eq!(result["outcome"], "in_progress");
        assert_eq!(result["reason"], "random_move_eval_limit");
        assert_eq!(result["adopted"], false);
        assert_eq!(result["plies"], 2);
        assert!(psv_records(&rejected).is_empty());
        assert!(
            String::from_utf8_lossy(&rejected.output.stdout)
                .contains("Rejected after random moves (--random-move-eval-limit): 1 games")
        );

        let kept = run_gensfen(
            "random-eval-keep",
            &["3c3d@5000", "2g2f@0"],
            false,
            3,
            None,
            &[&random_first[..], &["--random-move-eval-limit", "6000"]].concat(),
        );
        assert_result(&kept, "draw", "max_moves", true);
        assert_ne!(result_json(&kept)["diversions"][0]["chosen_move"], "2g2f");
        assert_eq!(psv_records(&kept).len(), 2);
    }
}
