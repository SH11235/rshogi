use anyhow::{Context, Result};
use rshogi_core::types::{Color, Move};

use super::adjudication::{DrawRule, ResignRule, RuleAdjudicator, ScoreAdjudicator};
use super::engine::{EngineProcess, PonderStats, ReportedEngineError};
use super::position::{
    ParsedPosition, apply_start_move, build_base_position, build_position, is_legal_game_move,
    plies_before_start,
};
use super::time_control::TimeControl;
use super::types::{EvalLog, GameOutcome, InfoCallback, SearchRequest};

/// 対局の通常結果や局面エラーと区別するエンジン通信障害。
#[derive(Debug)]
pub struct EngineFailure;

impl std::fmt::Display for EngineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("engine infrastructure error")
    }
}

impl std::error::Error for EngineFailure {}

/// ゲーム設定
pub struct GameConfig {
    /// 評価値による投了裁定。既定は無効。
    pub resign_rule: Option<ResignRule>,
    /// 自己視点の優勢評価による勝ち裁定。None で無効。
    pub win_rule: Option<ResignRule>,
    /// 評価値による引分裁定。既定は無効。
    pub draw_rule: Option<DrawRule>,
    /// 両側の自己視点の評価の一致による勝敗の裁定 (`ScoreAdjudicator::with_agreement`)。None で無効。
    pub agreement_rule: Option<ResignRule>,
    /// 引分とする総手数。開始局面までの手数 (SFEN の手数欄と開始手順) を含めて数える。
    pub max_moves: u32,
    /// 開始手順を USI 探索と千日手裁定に引き継ぐ。
    pub preserve_start_history: bool,
    pub timeout_margin_ms: u64,
    /// 時間制御なしの nodes/depth 探索の期限（1 手、正のミリ秒）。
    pub limit_only_timeout_ms: Option<u64>,
    /// 1 局の壁時計の上限 (ms)。各手の探索の前後に確かめ、超えていれば reason `game_time_limit` で打ち切る。
    /// 時計の時間切れとは別の、hang を検知するための運用上の上限。
    pub game_time_limit_ms: Option<u64>,
    /// 各手の開始前に確認する停止要求。探索中の割り込みは行わない。
    pub cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// パス権利の初期値 (先手, 後手)。None の場合はパス権なし。
    pub pass_rights: Option<(u8, u8)>,
    /// Some(n) の場合は `go depth n` を使用（byoyomi より優先）
    pub go_depth: Option<u32>,
    /// 先手に適用するノード数。Some(n) の場合は `go nodes n` を使用。
    pub go_nodes_black: Option<u64>,
    /// 後手に適用するノード数。Some(n) の場合は `go nodes n` を使用。
    pub go_nodes_white: Option<u64>,
}

/// 1手ごとに呼ばれるイベント
pub struct MoveEvent {
    pub ply: u32,
    pub side: Color,
    pub sfen_before: String,
    pub move_usi: String,
    /// エンジンが返した生の指し手文字列（合法手に正規化される前）
    pub raw_move_usi: Option<String>,
    pub elapsed_ms: u64,
    pub think_limit_ms: u64,
    pub timed_out: bool,
    pub eval: Option<EvalLog>,
    pub engine_label: String,
}

/// 対局結果
pub struct GameResult {
    pub outcome: GameOutcome,
    pub reason: String,
    pub plies: u32,
    /// 先手・後手の ponder 統計。両者無効なら None。
    pub ponder: Option<[PonderStats; 2]>,
}

/// 1局を実行する。
///
/// - `black`, `white`: エンジンプロセス（事前に spawn 済み）
/// - `start_pos`: 開始局面
/// - `tc`: 時間管理（コピーして内部で更新）
/// - `config`: ゲーム設定
/// - `game_id`: ゲーム番号
/// - `on_move`: 1手ごとに呼ばれるコールバック
/// - `info_cb`: info行受信時のコールバック（None ならスキップ）
pub fn run_game(
    black: &mut EngineProcess,
    white: &mut EngineProcess,
    start_pos: &ParsedPosition,
    tc: TimeControl,
    config: &GameConfig,
    game_id: u32,
    on_move: &mut dyn FnMut(&MoveEvent),
    info_cb: Option<Box<InfoCallback<'_>>>,
) -> Result<GameResult> {
    black.ponder_stats = PonderStats::default();
    white.ponder_stats = PonderStats::default();
    let result = run_game_inner(black, white, start_pos, tc, config, game_id, on_move, info_cb);
    let black_cleanup = black.stop_ponder();
    let white_cleanup = white.stop_ponder();
    black.turn_start = None;
    white.turn_start = None;
    let mut result = result;
    for cleanup in [black_cleanup, white_cleanup] {
        if let Err(cleanup) = cleanup {
            result = match result {
                Err(original) => {
                    Err(original.context(format!("ponder cleanup failed: {cleanup:#}")))
                }
                Ok(_) if cleanup.downcast_ref::<ReportedEngineError>().is_some() => {
                    Err(cleanup.context(EngineFailure))
                }
                Ok(result) => {
                    eprintln!("ponder cleanup failed: {cleanup:#}");
                    Ok(result)
                }
            };
        }
    }
    result.map(|mut result| {
        if black.ponder_enabled || white.ponder_enabled {
            result.ponder = Some([black.ponder_stats, white.ponder_stats]);
        }
        result
    })
}

fn run_game_inner(
    black: &mut EngineProcess,
    white: &mut EngineProcess,
    start_pos: &ParsedPosition,
    tc: TimeControl,
    config: &GameConfig,
    game_id: u32,
    on_move: &mut dyn FnMut(&MoveEvent),
    mut info_cb: Option<Box<InfoCallback<'_>>>,
) -> Result<GameResult> {
    anyhow::ensure!(
        config.limit_only_timeout_ms != Some(0),
        "limit_only_timeout_ms must be positive"
    );
    let pass_black = config.pass_rights.map(|(b, _)| b);
    let pass_white = config.pass_rights.map(|(_, w)| w);
    let mut pos = if config.preserve_start_history {
        build_base_position(start_pos, pass_black, pass_white)?
    } else {
        build_position(start_pos, pass_black, pass_white)?
    };
    let initial_sfen = pos.to_sfen();
    let initial_pass_rights = config
        .pass_rights
        .map(|_| (pos.pass_rights(Color::Black), pos.pass_rights(Color::White)));
    let mut moves = String::new();
    let mut rules = RuleAdjudicator::new(&pos);
    let mut history_plies = 0;
    if config.preserve_start_history {
        for mv in &start_pos.moves {
            let mover = pos.side_to_move();
            let (mv, gives_check) = apply_start_move(&mut pos, mv)?;
            if !moves.is_empty() {
                moves.push(' ');
            }
            moves.push_str(&mv.to_usi());
            history_plies += 1;
            anyhow::ensure!(
                rules.after_move(&pos, mover, gives_check, history_plies).is_none(),
                "start history already ended by repetition at history ply {history_plies}"
            );
        }
    }
    let mut scores = ScoreAdjudicator::new(config.resign_rule, config.win_rule, config.draw_rule)
        .with_agreement(config.agreement_rule);
    let game_start = std::time::Instant::now();
    let over_game_time_limit = || {
        config
            .game_time_limit_ms
            .is_some_and(|limit| game_start.elapsed() >= std::time::Duration::from_millis(limit))
    };
    let mut tc = tc;
    let mut outcome = GameOutcome::InProgress;
    let mut outcome_reason = "max_moves".to_string();
    let mut plies_played = 0u32;

    let game_moves_limit = config.max_moves.saturating_sub(plies_before_start(&pos));
    for ply_idx in 0..game_moves_limit {
        if config
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
        {
            return Ok(GameResult {
                outcome: GameOutcome::InProgress,
                reason: "cancelled".into(),
                plies: plies_played,
                ponder: None,
            });
        }
        if over_game_time_limit() {
            return Ok(GameResult {
                outcome: GameOutcome::InProgress,
                reason: "game_time_limit".into(),
                plies: plies_played,
                ponder: None,
            });
        }
        plies_played = ply_idx + 1;
        let side = pos.side_to_move();
        let engine = if side == Color::Black {
            &mut *black
        } else {
            &mut *white
        };
        let engine_label = engine.label.clone();
        let sfen_before = pos.to_sfen();
        let think_limit_ms = tc.think_limit_ms(side);
        let req = SearchRequest {
            sfen: &initial_sfen,
            moves: &moves,
            time_args: tc.time_args(),
            think_limit_ms,
            timeout_margin_ms: config.timeout_margin_ms,
            limit_only_timeout_ms: config.limit_only_timeout_ms,
            game_id,
            ply: plies_played,
            side,
            engine_label: engine_label.clone(),
            pass_rights: initial_pass_rights,
            go_depth: config.go_depth,
            go_nodes: if side == Color::Black {
                config.go_nodes_black
            } else {
                config.go_nodes_white
            },
        };
        let cb = info_cb.as_mut().map(|b| b.as_mut() as &mut dyn FnMut(&str, &SearchRequest<'_>));
        let search = engine.search(&req, cb).context(EngineFailure)?;
        let opponent_turn_start = std::time::Instant::now();

        if search.watchdog_fired {
            return Ok(GameResult {
                outcome: GameOutcome::InProgress,
                reason: "watchdog".into(),
                plies: plies_played,
                ponder: None,
            });
        }
        // 上限を越えた探索の結果 (終局手を含む) は勝敗に使わない。
        if over_game_time_limit() {
            return Ok(GameResult {
                outcome: GameOutcome::InProgress,
                reason: "game_time_limit".into(),
                plies: plies_played,
                ponder: None,
            });
        }
        let timed_out = search.timed_out;
        let mut move_usi = search.bestmove.clone().unwrap_or_else(|| "none".to_string());
        let mut raw_move_usi = None;
        let mut terminal = false;
        let elapsed_ms = search.elapsed_ms;
        let eval_log = search.eval.clone();

        if timed_out {
            outcome = if side == Color::Black {
                GameOutcome::WhiteWin
            } else {
                GameOutcome::BlackWin
            };
            outcome_reason = "timeout".to_string();
            terminal = true;
            if search.bestmove.is_none() {
                move_usi = "timeout".to_string();
            }
        } else if let Some(ref mv_str) = search.bestmove {
            raw_move_usi = Some(mv_str.clone());
            match mv_str.as_str() {
                "resign" => {
                    move_usi = mv_str.clone();
                    outcome = if side == Color::Black {
                        GameOutcome::WhiteWin
                    } else {
                        GameOutcome::BlackWin
                    };
                    outcome_reason = "resign".to_string();
                    terminal = true;
                }
                "win" => {
                    move_usi = mv_str.clone();
                    outcome = if side == Color::Black {
                        GameOutcome::BlackWin
                    } else {
                        GameOutcome::WhiteWin
                    };
                    outcome_reason = "win".to_string();
                    terminal = true;
                }
                _ => match Move::from_usi(mv_str) {
                    Some(mv) if is_legal_game_move(&pos, mv) => {
                        let gives_check = if mv.is_pass() {
                            false
                        } else {
                            pos.gives_check(mv)
                        };
                        pos.do_move(mv, gives_check);
                        // 特殊応答や不正手は追加しない。受信文字列の余分な末尾なども引き継がない。
                        move_usi = mv.to_usi();
                        if !moves.is_empty() {
                            moves.push(' ');
                        }
                        moves.push_str(&move_usi);
                        if let Some(verdict) = rules
                            .after_move(&pos, side, gives_check, history_plies + plies_played)
                            .or_else(|| scores.after_move(side, eval_log.as_ref(), plies_played))
                        {
                            outcome = verdict.outcome;
                            outcome_reason = verdict.reason.to_string();
                            terminal = true;
                        }
                        tc.update_after_move(side, search.elapsed_ms);
                        raw_move_usi = (move_usi != *mv_str).then(|| mv_str.clone());
                    }
                    _ => {
                        outcome = if side == Color::Black {
                            GameOutcome::WhiteWin
                        } else {
                            GameOutcome::BlackWin
                        };
                        outcome_reason = "illegal_move".to_string();
                        terminal = true;
                        move_usi = "illegal".to_string();
                    }
                },
            }
        } else {
            outcome = if side == Color::Black {
                GameOutcome::WhiteWin
            } else {
                GameOutcome::BlackWin
            };
            outcome_reason = "no_bestmove".to_string();
            terminal = true;
        }

        let event = MoveEvent {
            ply: plies_played,
            side,
            sfen_before,
            move_usi,
            raw_move_usi,
            elapsed_ms,
            think_limit_ms,
            timed_out,
            eval: eval_log,
            engine_label: engine_label.clone(),
        };
        on_move(&event);

        if terminal || outcome != GameOutcome::InProgress {
            break;
        }
        if ply_idx + 2 < game_moves_limit {
            let ponder_req = SearchRequest {
                sfen: &initial_sfen,
                moves: &moves,
                time_args: tc.time_args(),
                think_limit_ms: tc.think_limit_ms(side),
                timeout_margin_ms: config.timeout_margin_ms,
                limit_only_timeout_ms: config.limit_only_timeout_ms,
                game_id,
                ply: plies_played + 2,
                side,
                engine_label,
                pass_rights: initial_pass_rights,
                go_depth: config.go_depth,
                go_nodes: if side == Color::Black {
                    config.go_nodes_black
                } else {
                    config.go_nodes_white
                },
            };
            engine.start_ponder(&ponder_req, &pos).context(EngineFailure)?;
        }
        let opponent = if side == Color::Black {
            &mut *white
        } else {
            &mut *black
        };
        if opponent.ponder_enabled {
            opponent.turn_start = Some(opponent_turn_start);
        }
    }

    if outcome == GameOutcome::InProgress {
        outcome = GameOutcome::Draw;
        outcome_reason = "max_moves".to_string();
    }

    Ok(GameResult {
        outcome,
        reason: outcome_reason,
        plies: plies_played,
        ponder: None,
    })
}
