//! MovePicker（指し手オーダリング）
//!
//! 探索中に指し手を効率的に順序付けして返すコンポーネント。
//! Alpha-Beta探索の効率を最大化するため、カットオフを起こしやすい手を先に返す。
//!
//! ## Lazy Generation
//!
//! MovePickerは指し手を段階的に生成する（lazy generation）。
//! LMP等の枝刈り条件が成立したら、`skip_quiets()`を呼び出すことで
//! 残りのquiet手の生成をスキップできる。
//!
//! ## History参照を保持しない設計
//!
//! 再帰呼び出し時の参照エイリアス問題を避けるため、MovePickerはHistory参照を
//! フィールドとして保持しない。代わりに、`next_move()`メソッドでHistoryTables
//! への参照を受け取る。
//!
//! ## Stage
//!
//! 指し手生成は複数の段階（Stage）に分けて行われる：
//!
//! ### 通常探索（王手なし）
//! 1. MainTT - 置換表の指し手
//! 2. CaptureInit - 捕獲手の生成
//! 3. GoodCapture - 良い捕獲手（SEE >= threshold）
//! 4. QuietInit - 静かな手の生成
//! 5. GoodQuiet - 良い静かな手
//! 6. BadCapture - 悪い捕獲手
//! 7. BadQuiet - 悪い静かな手
//!
//! ### 王手回避
//! 1. EvasionTT - 置換表の指し手
//! 2. EvasionInit - 回避手の生成
//! 3. Evasion - 回避手
//!
//! ### 静止探索
//! 1. QSearchTT - 置換表の指し手
//! 2. QCaptureInit - 捕獲手の生成
//! 3. QCapture - 捕獲手

use std::mem::MaybeUninit;

use super::history::{ButterflyHistory, PieceToHistory};
use super::search_helpers::cont_history_key;
use super::types::StackArray;
use super::{HistoryTables, LOW_PLY_HISTORY_SIZE, SharedHistories};
use crate::movegen::{
    ExtMove, ExtMoveBuffer, GenType, generate_drops, generate_quiet_board_moves, generate_with_type,
};
use crate::position::Position;
use crate::types::{Color, DEPTH_QS, Depth, Move, Piece, PieceType, Square, Value};

// =============================================================================
// Stage（指し手生成の段階）
// =============================================================================

/// 指し手生成の段階
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Stage {
    // 通常探索（王手なし）
    /// 置換表の指し手
    MainTT,
    /// ProbCut: 置換表の指し手
    ProbCutTT,
    /// 捕獲手の生成
    CaptureInit,
    /// ProbCut: 捕獲手生成
    ProbCutInit,
    /// ProbCut: SEEしきい値付き捕獲
    ProbCut,
    /// 良い捕獲手（SEE >= threshold）
    GoodCapture,
    /// 静かな手の生成
    QuietInit,
    /// 良い静かな手
    GoodQuiet,
    /// 悪い捕獲手
    BadCapture,
    /// 悪い静かな手
    BadQuiet,

    // 王手回避
    /// 置換表の指し手（回避）
    EvasionTT,
    /// 回避手の生成
    EvasionInit,
    /// 回避手
    Evasion,

    // 静止探索
    /// 置換表の指し手（静止探索）
    QSearchTT,
    /// 静止探索用捕獲手の生成
    QCaptureInit,
    /// 静止探索用捕獲手
    QCapture,
}

impl Stage {
    /// 次のステージを取得
    pub fn next(self) -> Self {
        match self {
            Stage::MainTT => Stage::CaptureInit,
            Stage::CaptureInit => Stage::GoodCapture,
            Stage::ProbCutTT => Stage::ProbCutInit,
            Stage::ProbCutInit => Stage::ProbCut,
            Stage::ProbCut => Stage::ProbCut, // 終端
            Stage::GoodCapture => Stage::QuietInit,
            Stage::QuietInit => Stage::GoodQuiet,
            Stage::GoodQuiet => Stage::BadCapture,
            Stage::BadCapture => Stage::BadQuiet,
            Stage::BadQuiet => Stage::BadQuiet, // 終端

            Stage::EvasionTT => Stage::EvasionInit,
            Stage::EvasionInit => Stage::Evasion,
            Stage::Evasion => Stage::Evasion, // 終端

            Stage::QSearchTT => Stage::QCaptureInit,
            Stage::QCaptureInit => Stage::QCapture,
            Stage::QCapture => Stage::QCapture, // 終端
        }
    }
}

// =============================================================================
// MovePicker
// =============================================================================

/// 指し手オーダリング器（History参照を保持しない設計）
///
/// 探索中に指し手を効率的に順序付けして返す。
/// History統計を参照してスコアリングを行う。
///
/// ## 借用問題の解決
///
/// `MovePicker`は`Position`や`HistoryTables`への参照をフィールドとして保持しない。
/// 代わりに、`next_move()`メソッドでこれらの参照を受け取る。
/// これにより、探索ループ内で`pos.do_move()`を呼び出す際や、
/// 再帰呼び出し時のHistory参照エイリアス問題を回避できる。
///
/// ## 使用パターン
///
/// ```ignore
/// let mut mp = MovePicker::new(pos, tt_move, depth, ply, generate_all);
/// loop {
///     let mv = { let h = unsafe { ctx.history.as_ref_unchecked() }; mp.next_move(pos, h, ctx.shared, &st.stack) };
///     if mv == Move::NONE { break; }
///     // LMPチェック
///     if lmp_condition && mp.is_quiet_stage() && !is_capture {
///         mp.skip_quiets();
///         continue;
///     }
///     // 再帰（この時点で &HistoryTables は存在しない）
///     let value = search_node(...);
/// }
/// ```
pub struct MovePicker {
    // History参照は保持しない（next_move時に渡す）

    // 状態
    stage: Stage,
    tt_move: Move,
    probcut_threshold: Option<Value>,
    /// 探索の深さ（部分ソートの閾値計算に使用）
    depth: Depth,
    ply: i32,
    skip_quiets: bool,
    generate_all_legal_moves: bool,

    // 初期化時にキャッシュする情報
    side_to_move: Color,
    pawn_key: u64,

    // 指し手バッファ（MaybeUninitにより初期化コストゼロ）
    moves: ExtMoveBuffer,
    cur: usize,
    end_cur: usize,
    end_bad_captures: usize,
    end_captures: usize,
    end_generated: usize,
}

impl MovePicker {
    /// 通常探索・静止探索用コンストラクタ（History参照を保持しない）
    ///
    /// `pos`は初期化時のみ使用し、フィールドとして保持しない。
    /// 履歴と手前の手のキーは、`next_move` に渡された表と探索スタックから、
    /// その段階のスコアリング時に読む。
    pub fn new(
        pos: &Position,
        tt_move: Move,
        depth: Depth,
        ply: i32,
        generate_all_legal_moves: bool,
    ) -> Self {
        let stage = if pos.in_check() {
            // 王手回避
            if tt_move.is_some() && pos.pseudo_legal_with_all(tt_move, generate_all_legal_moves) {
                Stage::EvasionTT
            } else {
                Stage::EvasionInit
            }
        } else if depth > DEPTH_QS {
            // 通常探索
            if tt_move.is_some() && pos.pseudo_legal_with_all(tt_move, generate_all_legal_moves) {
                Stage::MainTT
            } else {
                Stage::CaptureInit
            }
        } else {
            // 静止探索
            if tt_move.is_some() && pos.pseudo_legal_with_all(tt_move, generate_all_legal_moves) {
                Stage::QSearchTT
            } else {
                Stage::QCaptureInit
            }
        };

        Self {
            stage,
            tt_move,
            probcut_threshold: None,
            depth,
            ply,
            skip_quiets: false,
            generate_all_legal_moves,
            side_to_move: pos.side_to_move(),
            pawn_key: pos.pawn_key(),
            moves: ExtMoveBuffer::new(),
            cur: 0,
            end_cur: 0,
            end_bad_captures: 0,
            end_captures: 0,
            end_generated: 0,
        }
    }

    /// 王手回避専用コンストラクタ（シンプル版）
    pub fn new_evasions(
        pos: &Position,
        tt_move: Move,
        ply: i32,
        generate_all_legal_moves: bool,
    ) -> Self {
        debug_assert!(pos.in_check());

        let stage =
            if tt_move.is_some() && pos.pseudo_legal_with_all(tt_move, generate_all_legal_moves) {
                Stage::EvasionTT
            } else {
                Stage::EvasionInit
            };

        Self {
            stage,
            tt_move,
            probcut_threshold: None,
            depth: DEPTH_QS,
            ply,
            skip_quiets: false,
            generate_all_legal_moves,
            side_to_move: pos.side_to_move(),
            pawn_key: pos.pawn_key(),
            moves: ExtMoveBuffer::new(),
            cur: 0,
            end_cur: 0,
            end_bad_captures: 0,
            end_captures: 0,
            end_generated: 0,
        }
    }

    /// ProbCut専用コンストラクタ
    pub fn new_probcut(
        pos: &Position,
        tt_move: Move,
        threshold: Value,
        ply: i32,
        generate_all_legal_moves: bool,
    ) -> Self {
        debug_assert!(!pos.in_check());

        let stage = if tt_move.is_some()
            && pos.capture_stage(tt_move)
            && pos.pseudo_legal_with_all(tt_move, generate_all_legal_moves)
        {
            Stage::ProbCutTT
        } else {
            Stage::ProbCutInit
        };

        Self {
            stage,
            tt_move,
            probcut_threshold: Some(threshold),
            depth: DEPTH_QS,
            ply,
            skip_quiets: false,
            generate_all_legal_moves,
            side_to_move: pos.side_to_move(),
            pawn_key: pos.pawn_key(),
            moves: ExtMoveBuffer::new(),
            cur: 0,
            end_cur: 0,
            end_bad_captures: 0,
            end_captures: 0,
            end_generated: 0,
        }
    }

    /// quiet手の生成をスキップ（LMP条件成立時に呼び出す）
    ///
    /// フラグのみ設定する。実際のステージ遷移は next_move() 側で処理される。
    pub fn skip_quiets(&mut self) {
        self.skip_quiets = true;
    }

    /// 現在のステージがquiet段階かどうかを返す
    ///
    /// LMP発火条件の判定に使用する。quiet段階（QuietInit, GoodQuiet, BadQuiet）で
    /// のみLMPを発火させ、captureは残す。
    #[inline]
    pub fn is_quiet_stage(&self) -> bool {
        matches!(self.stage, Stage::QuietInit | Stage::GoodQuiet | Stage::BadQuiet)
    }

    /// 現在のステージを取得（デバッグ用）
    #[inline]
    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// 次の指し手を返す
    ///
    /// 指し手が尽きたら `Move::NONE` を返す。
    ///
    /// `Move::NONE` を除き、返す手は常に現局面で pseudo-legal である。
    /// TT 手はコンストラクタで `pseudo_legal_with_all` による検査済みであり、
    /// それ以外の手は指し手生成器の出力である。
    /// 通常探索・root・qsearch・probcut の各ループはこの契約に依存し、`is_legal` だけを検査する。
    /// 将来 killer 段など生成器以外から手を返す段を追加する場合は、TT 手と同じ検査が必要である。
    ///
    /// ## 引数
    /// - `pos`: 現在の局面への参照（各呼び出しで一時的に借用）
    /// - `history`: HistoryTablesへの参照（スコアリング時に使用）
    /// - `shared`: スレッド間で共有する履歴（スコアリング時に使用）
    /// - `stack`: 探索スタック。静かな手と王手回避手のスコアリング時に、`ply` より手前のキーを読む
    ///
    /// ## 使用パターン
    ///
    /// ```ignore
    /// let mv = ctx.history.with_read(|h| mp.next_move(pos, h, ctx.shared, &st.stack));
    /// ```
    pub fn next_move(
        &mut self,
        pos: &Position,
        history: &HistoryTables,
        shared: &SharedHistories,
        stack: &StackArray,
    ) -> Move {
        loop {
            match self.stage {
                // ==============================
                // TT手を返す
                // ==============================
                Stage::MainTT | Stage::EvasionTT | Stage::QSearchTT | Stage::ProbCutTT => {
                    self.stage = self.stage.next();
                    return self.tt_move;
                }

                // ==============================
                // 捕獲手の生成
                // ==============================
                Stage::CaptureInit | Stage::QCaptureInit | Stage::ProbCutInit => {
                    self.init_captures(pos, history);
                    self.stage = self.stage.next();
                }

                // ==============================
                // 良い捕獲手を返す
                // ==============================
                Stage::GoodCapture => {
                    if let Some(m) = self.select_good_capture(pos) {
                        return m;
                    }
                    // 常に QuietInit へ遷移。skip_quiets は
                    // QuietInit/GoodQuiet/BadQuiet 側で判定する。
                    self.stage = Stage::QuietInit;
                }

                // ==============================
                // 静かな手の生成
                // ==============================
                Stage::QuietInit => {
                    if !self.skip_quiets {
                        self.init_quiets(pos, history, shared, stack);
                    }
                    self.stage = Stage::GoodQuiet;
                }

                // ==============================
                // 良い静かな手を返す
                // partial_insertion_sortで高スコア手が先頭に来るが、
                // 全quiet手を走査してthreshold超の手を返す
                // ==============================
                Stage::GoodQuiet => {
                    if !self.skip_quiets {
                        self.end_cur = self.end_generated;
                        if let Some(m) = self.select_good_quiet() {
                            return m;
                        }
                    }

                    // 悪い捕獲手の準備
                    self.cur = 0;
                    self.end_cur = self.end_bad_captures;
                    self.stage = Stage::BadCapture;
                }

                // ==============================
                // 悪い捕獲手を返す
                // ==============================
                Stage::BadCapture => {
                    if let Some(m) = self.select_simple() {
                        return m;
                    }

                    // endCapturesからquiet手全体を再走査
                    self.cur = self.end_captures;
                    self.end_cur = self.end_generated;
                    self.stage = Stage::BadQuiet;
                }

                // ==============================
                // 悪い静かな手を返す
                // ==============================
                Stage::BadQuiet => {
                    if !self.skip_quiets {
                        // endCaptures から全quiet手を再走査し、
                        // value <= GOOD_QUIET_THRESHOLD の手のみ返す
                        if let Some(m) = self.select_bad_quiet() {
                            return m;
                        }
                    }
                    return Move::NONE;
                }

                // ==============================
                // 回避手の生成
                // ==============================
                Stage::EvasionInit => {
                    self.init_evasions(pos, history, stack);
                    self.stage = Stage::Evasion;
                }

                // ==============================
                // 回避手を返す
                // ==============================
                Stage::Evasion => {
                    return self.select_simple().unwrap_or(Move::NONE);
                }

                // ==============================
                // 静止探索用捕獲手を返す
                // ==============================
                Stage::QCapture => {
                    return self.select_simple().unwrap_or(Move::NONE);
                }

                // ==============================
                // ProbCut: SEEが閾値以上の捕獲のみ
                // ==============================
                Stage::ProbCut => {
                    if let Some(th) = self.probcut_threshold {
                        return self.select_probcut(pos, th).unwrap_or(Move::NONE);
                    }
                    return Move::NONE;
                }
            }
        }
    }

    // =========================================================================
    // 生成と並べ替え
    // =========================================================================

    // 以下の 3 つは呼び出し元に展開させない。展開すると、手を 1 つ取り出すだけの呼び出しも
    // 生成と採点に使うレジスタの退避・アドレスの計算を毎回払う。

    /// 捕獲手を生成・採点し、全体を降順に並べる。
    #[inline(never)]
    fn init_captures(&mut self, pos: &Position, history: &HistoryTables) {
        self.cur = 0;
        self.end_bad_captures = 0;
        self.moves.clear();
        let gen_type = if self.generate_all_legal_moves {
            GenType::CapturesAll
        } else {
            GenType::Captures
        };
        self.end_cur = generate_with_type(pos, gen_type, &mut self.moves, None);
        self.end_captures = self.end_cur;

        self.score_captures(pos, history);
        sort_descending(&mut self.moves.as_mut_slice()[..self.end_cur]);
    }

    /// 静かな手を捕獲手の後ろに生成・採点し、深さで決まる閾値以上の手を降順に並べる。
    #[inline(never)]
    fn init_quiets(
        &mut self,
        pos: &Position,
        history: &HistoryTables,
        shared: &SharedHistories,
        stack: &StackArray,
    ) {
        self.moves.set_len(self.end_captures);
        generate_quiet_board_moves(pos, &mut self.moves, self.generate_all_legal_moves);
        let first_drop = self.moves.len();
        generate_drops(pos, &mut self.moves);
        self.end_cur = self.moves.len();
        self.end_generated = self.end_cur;
        self.cur = self.end_captures;

        self.score_quiets(pos, history, shared, stack, first_drop);

        // depth が浅いほど閾値が高く、並べる手が少ない。
        let limit = -3560 * self.depth;
        debug_assert!(self.end_captures <= self.moves.len());
        // SAFETY: end_captures <= moves.len() は MovePicker の不変条件。
        let quiets = unsafe { self.moves.as_mut_slice().get_unchecked_mut(self.end_captures..) };
        let count = quiets.len();
        partial_insertion_sort(quiets, count, limit);
    }

    /// 王手の回避手を生成・採点し、全体を降順に並べる。
    #[inline(never)]
    fn init_evasions(&mut self, pos: &Position, history: &HistoryTables, stack: &StackArray) {
        self.moves.clear();
        let gen_type = if self.generate_all_legal_moves {
            GenType::EvasionsAll
        } else {
            GenType::Evasions
        };
        self.cur = 0;
        self.end_cur = generate_with_type(pos, gen_type, &mut self.moves, None);
        self.end_generated = self.end_cur;

        self.score_evasions(pos, history, stack);
        sort_descending(&mut self.moves.as_mut_slice()[..self.end_cur]);
    }

    // =========================================================================
    // スコアリング
    // =========================================================================

    /// 捕獲手のスコアを計算
    fn score_captures(&mut self, pos: &Position, history: &HistoryTables) {
        debug_assert!(self.cur <= self.end_cur && self.end_cur <= self.moves.len());
        // SAFETY: cur <= end_cur <= moves.len() は MovePicker の不変条件。
        for ext in unsafe { self.moves.as_mut_slice().get_unchecked_mut(self.cur..self.end_cur) } {
            let m = ext.mv;
            let to = m.to();
            let pc = m.moved_piece_after();
            let captured = pos.piece_on(to);
            let captured_pt = captured.piece_type();

            // MVV + CaptureHistory + 王手ボーナス
            let mut value = history.capture_history.get(pc, to, captured_pt) as i32;
            value += 7 * piece_value(captured);

            set_value(ext, value);
        }
    }

    /// 静かな手のスコアを計算。`first_drop` 番目から後ろは駒打ち、その前は盤上の駒の手であること。
    fn score_quiets(
        &mut self,
        pos: &Position,
        history: &HistoryTables,
        shared: &SharedHistories,
        stack: &StackArray,
        first_drop: usize,
    ) {
        let us = self.side_to_move;
        let pawn_idx = shared.pawn_history_index(self.pawn_key);
        debug_assert!(self.cur <= first_drop && first_drop <= self.moves.len());
        let moves = &mut self.moves.as_mut_slice()[self.cur..];
        let (board_moves, drops) = moves.split_at_mut(first_drop - self.cur);
        let ply = self.ply;
        let [ch0, ch1, ch2, ch3, ch5] = [1, 2, 3, 4, 6].map(|back| {
            let key = cont_history_key(stack, ply, back);
            history.continuation_history[key.in_check as usize][key.capture as usize]
                .get_table(key.piece, key.to)
        });
        let checks = CheckSquareTable::new(pos);

        for ext in board_moves {
            let m = ext.mv;
            let to = m.to();
            let pc = m.moved_piece_after();

            let mut value = 2 * history.main_history.get(us, m) as i32;
            value += 2 * shared.pawn_history(pawn_idx, pc, to) as i32;
            value += ch0.get(pc, to) as i32;
            value += ch1.get(pc, to) as i32;
            value += ch2.get(pc, to) as i32;
            value += ch3.get(pc, to) as i32;
            value += ch5.get(pc, to) as i32;

            if checks.contains(pc, to) && pos.see_ge(m, QUIET_CHECK_SEE_THRESHOLD) {
                value += QUIET_CHECK_BONUS;
            }

            set_value(ext, value);
        }

        if !drops.is_empty() {
            let mut scores = DropScores::unfilled();
            scores.fill(pos, &history.main_history, [ch0, ch1, ch2, ch3, ch5]);
            for ext in drops {
                let m = ext.mv;
                let pawn = shared.pawn_history(pawn_idx, m.moved_piece_after(), m.to());
                // SAFETY: 生成された駒打ちなので、打つ駒は手番の持ち駒にある。
                let score = unsafe { scores.get(m) };
                set_value(ext, score + 2 * pawn as i32);
            }
        }

        if self.ply < LOW_PLY_HISTORY_SIZE as i32 {
            debug_assert!(self.ply >= 0, "ply must be non-negative: {}", self.ply);
            let low_ply_idx = self.ply as usize;
            let divisor = 1 + low_ply_idx as i64;
            // 除数はループ内で一定なので、除算命令の代わりに逆数の乗算で割る。
            // 逆数を真の値より大きくしてあり、被除数の絶対値は 2^18 以下なので、床に丸めた積は
            // 非負なら商そのもの、負なら 0 方向に丸めた商より 1 小さい。
            let reciprocal = (1_i64 << 32) / divisor + 1;
            for ext in moves {
                let low_ply = history.low_ply_history.get(low_ply_idx, ext.mv);
                let scaled = 8 * i64::from(low_ply);
                let quotient = ((scaled * reciprocal) >> 32) + i64::from(scaled < 0);
                debug_assert_eq!(quotient, scaled / divisor);
                set_value(ext, ext.value + quotient as i32);
            }
        }
    }

    /// 回避手のスコアを計算
    fn score_evasions(&mut self, pos: &Position, history: &HistoryTables, stack: &StackArray) {
        let us = self.side_to_move;
        let key = cont_history_key(stack, self.ply, 1);
        let ch = history.continuation_history[key.in_check as usize][key.capture as usize]
            .get_table(key.piece, key.to);

        debug_assert!(self.cur <= self.end_cur && self.end_cur <= self.moves.len());
        // SAFETY: cur <= end_cur <= moves.len() は MovePicker の不変条件。
        for ext in unsafe { self.moves.as_mut_slice().get_unchecked_mut(self.cur..self.end_cur) } {
            let m = ext.mv;
            let to = m.to();
            let pc = m.moved_piece_after();

            let value = if pos.capture_stage(m) {
                // 捕獲手は駒価値 + 履歴の和 (最大でも数万) を必ず超えるボーナス
                let captured = pos.piece_on(to);
                piece_value(captured) + CAPTURE_EVASION_BONUS
            } else {
                // 静かな手はHistory
                history.main_history.get(us, m) as i32 + ch.get(pc, to) as i32
            };
            set_value(ext, value);
        }
    }

    // =========================================================================
    // ヘルパー
    // =========================================================================

    /// 良い捕獲手を選択（SEE >= threshold）
    fn select_good_capture(&mut self, pos: &Position) -> Option<Move> {
        while self.cur < self.end_cur {
            let ext = self.moves.get(self.cur);
            self.cur += 1;

            // TT手は既に返したのでスキップ
            if ext.mv == self.tt_move {
                continue;
            }

            // SEEで閾値以上の手のみ
            let threshold = Value::new(-ext.value / 18);
            if pos.see_ge(ext.mv, threshold) {
                return Some(ext.mv);
            } else {
                // 悪い捕獲手は後回し
                self.moves.swap(self.end_bad_captures, self.cur - 1);
                self.end_bad_captures += 1;
            }
        }
        None
    }

    /// GoodQuiet用: value > GOOD_QUIET_THRESHOLD の手のみ返す
    fn select_good_quiet(&mut self) -> Option<Move> {
        const GOOD_QUIET_THRESHOLD: i32 = -14000;
        while self.cur < self.end_cur {
            let ext = self.moves.get(self.cur);
            self.cur += 1;

            if ext.mv == self.tt_move {
                continue;
            }

            if ext.value > GOOD_QUIET_THRESHOLD {
                return Some(ext.mv);
            }
        }
        None
    }

    /// BadQuiet用: value <= GOOD_QUIET_THRESHOLD の手のみ返す
    fn select_bad_quiet(&mut self) -> Option<Move> {
        const GOOD_QUIET_THRESHOLD: i32 = -14000;
        while self.cur < self.end_cur {
            let ext = self.moves.get(self.cur);
            self.cur += 1;

            if ext.mv == self.tt_move {
                continue;
            }

            if ext.value <= GOOD_QUIET_THRESHOLD {
                return Some(ext.mv);
            }
        }
        None
    }

    /// シンプルな手の選択（TT手スキップのみ）
    fn select_simple(&mut self) -> Option<Move> {
        while self.cur < self.end_cur {
            let ext = self.moves.get(self.cur);
            self.cur += 1;

            // TT手は既に返したのでスキップ
            if ext.mv == self.tt_move {
                continue;
            }

            return Some(ext.mv);
        }
        None
    }

    /// 静止探索の生成済みの取る手から、条件を満たす手を元の順序で返す。
    pub(super) fn next_qsearch_capture(&mut self, mut keep: impl FnMut(Move) -> bool) -> Move {
        debug_assert_eq!(self.stage, Stage::QCapture);
        while let Some(mv) = self.select_simple() {
            if keep(mv) {
                return mv;
            }
        }
        Move::NONE
    }

    /// ProbCut用の手の選択（SEE閾値チェック）
    fn select_probcut(&mut self, pos: &Position, threshold: Value) -> Option<Move> {
        while self.cur < self.end_cur {
            let ext = self.moves.get(self.cur);
            self.cur += 1;

            // TT手は既に返したのでスキップ
            if ext.mv == self.tt_move {
                continue;
            }

            if pos.see_ge(ext.mv, threshold) {
                return Some(ext.mv);
            }
        }
        None
    }
}

// MovePickerIter は History 参照を引数で渡す新しい設計では使用できないため削除
// 代わりに、探索ループ内で直接 mp.next_move(pos, history) を呼び出す

// =============================================================================
// ユーティリティ関数
// =============================================================================

/// 移動後の駒種と升から、王手になる升かどうかを分岐なしで引く表。
///
/// 駒種ごとに、升の番号の bit をそのまま 2 語に並べる (`Bitboard` は 63 升で語が分かれる)。
struct CheckSquareTable([[u64; 2]; 16]);

impl CheckSquareTable {
    #[inline]
    fn new(pos: &Position) -> Self {
        let mut table = [[0; 2]; 16];
        for raw in 1..=PieceType::NUM as u8 {
            if let Some(pt) = PieceType::from_u8(raw) {
                let squares = pos.check_squares(pt);
                table[raw as usize] = [squares.p0() | (squares.p1() << 63), squares.p1() >> 1];
            }
        }
        Self(table)
    }

    #[inline(always)]
    fn contains(&self, pc: Piece, to: Square) -> bool {
        let sq = to.index();
        (self.0[pc.index() & 15][(sq >> 6) & 1] >> (sq & 63)) & 1 != 0
    }
}

/// 手はそのままで、採点した値を書く。
#[inline(always)]
fn set_value(ext: &mut ExtMove, value: i32) {
    write_bits(ext, to_bits(ExtMove::new(ext.mv, value)));
}

/// 手と値を 1 つの整数にする。
#[inline(always)]
fn to_bits(ext: ExtMove) -> u64 {
    // SAFETY: ExtMove は u32 と i32 だけの repr(C) で、隙間が無く u64 と大きさが等しい。
    unsafe { std::mem::transmute(ext) }
}

/// 手と値を 1 回の 8 byte の書き込みで置く。
///
/// 並べ替えは手と値をまとめて読む。4 byte ずつ書くと、直後のその読み出しが書き込みバッファから
/// 値を受け取れず、書き込みがキャッシュに届くまで待たされる。
#[inline(always)]
fn write_bits(ext: &mut ExtMove, bits: u64) {
    // SAFETY: 書く先は ext の 8 byte ちょうどで、どの bit の並びも ExtMove として有効。
    // 整列は 4 byte しか保証されないので unaligned で書く。
    unsafe { std::ptr::from_mut(ext).cast::<u64>().write_unaligned(bits) };
}

/// 静かな王手に加点する SEE の下限
const QUIET_CHECK_SEE_THRESHOLD: Value = Value::new(-75);

/// SEE の下限を満たす静かな王手への加点
const QUIET_CHECK_BONUS: i32 = 16384;

/// 打つ駒種と升から、pawn history 以外の採点の和を引く表。
///
/// 同じ駒を打つ手の履歴は、どの表でも升の順に並んだ 1 列に収まる。手ごとに 6 つの表を引く
/// 代わりに、列どうしを SIMD で足しておく。手番の持ち駒に無い駒種の列は書かない。
struct DropScores([[MaybeUninit<i32>; Self::STRIDE]; 8]);

impl DropScores {
    /// `Move` の下位 bit (打つ駒種と升) をそのまま添字にするための、1 駒種の間隔。
    const STRIDE: usize = 128;

    /// 何も書いていない表。表は 4KB あり、書いた後に返すとその写しが残るので、`fill` と分ける。
    #[inline(always)]
    fn unfilled() -> Self {
        Self([[MaybeUninit::uninit(); Self::STRIDE]; 8])
    }

    /// `pos` の手番の持ち駒にある駒種の列を書く。
    #[inline(always)]
    fn fill(
        &mut self,
        pos: &Position,
        main_history: &ButterflyHistory,
        continuations: [&PieceToHistory; 5],
    ) {
        let us = pos.side_to_move();
        let hand = pos.hand(us);
        let empties = !pos.occupied();
        for pt in PieceType::HAND_PIECES {
            if !hand.has(pt) {
                continue;
            }
            let main = main_history.drop_row(us, pt);
            let [c0, c1, c2, c3, c5] = continuations.map(|ch| ch.row(Piece::make(us, pt)));
            let row = &mut self.0[pt as usize];
            for (i, sum) in row.iter_mut().take(Square::NUM).enumerate() {
                sum.write(
                    2 * main[i].get() as i32
                        + c0[i].get() as i32
                        + c1[i].get() as i32
                        + c2[i].get() as i32
                        + c3[i].get() as i32
                        + c5[i].get() as i32,
                );
            }
            for to in (pos.check_squares(pt) & empties).iter() {
                if pos.see_ge(Move::new_drop(pt, to), QUIET_CHECK_SEE_THRESHOLD) {
                    // SAFETY: 盤の 81 升ぶんは直前のループで書いてある。
                    *unsafe { row[to.index()].assume_init_mut() } += QUIET_CHECK_BONUS;
                }
            }
        }
    }

    /// # Safety
    /// `mv` は駒打ちで、打つ駒が `fill` に渡した局面の手番の持ち駒にあること。
    #[inline(always)]
    unsafe fn get(&self, mv: Move) -> i32 {
        debug_assert!(mv.is_drop());
        let index = mv.history_index() & (8 * Self::STRIDE - 1);
        // SAFETY: 添字は & で範囲内に収まる。持ち駒にある駒種の列は、盤の 81 升ぶんすべて書いてある。
        unsafe { self.0.as_flattened().get_unchecked(index).assume_init() }
    }
}

/// 王手の回避手で、駒を取る手を静かな手より先に並べるための加点。
/// `sort_descending_by_rank` で並べられる範囲に収める。
const CAPTURE_EVASION_BONUS: i32 = 1 << 20;

/// この手数以下は挿入ソートで並べる。ごく短い列は挿入ソートのほうが速い。
const INSERTION_SORT_MAX: usize = 6;

/// この手数以下は順位を数えて並べる。手数の 2 乗の比較をするので、極端に長い列には使わない。
const RANK_SORT_MAX: usize = 128;

/// 順位で並べるときのキーのうち、元の位置に使う bit 数
const RANK_INDEX_BITS: u32 = RANK_SORT_MAX.trailing_zeros();
const _: () = assert!(RANK_SORT_MAX.is_power_of_two());

/// 順位で並べられる値の範囲 (`-RANK_VALUE_LIMIT..RANK_VALUE_LIMIT`)
const RANK_VALUE_LIMIT: i32 = 1 << (31 - RANK_INDEX_BITS);

/// 部分ソート。
///
/// `limit` 以上のスコアの手を先頭に集め、降順でソートする。同じスコアの手は集めた順を保つ
/// (先頭から 1 手ずつ挿入ソートした場合と同じ並びになる)。
/// 先頭要素（index 0）はスコアによらず sorted 領域に入れ、index 1 から走査する。
///
/// ## 戻り値
/// sorted 領域の末尾インデックス（sorted_end）を返す。
/// sorted 領域は `[0, sorted_end]`（inclusive）。
/// - `end <= 1` の場合は 0 を返す（ソート不要）
#[inline]
fn partial_insertion_sort(moves: &mut [ExtMove], end: usize, limit: i32) -> usize {
    if end <= 1 {
        return 0;
    }
    let moves = &mut moves[..end];
    // limit 以上の手を出会った順に前へ集める。先頭の手は値によらず前の側に入る。
    let mut sorted_end = 0;
    for p in 1..end {
        // SAFETY: sorted_end は 1 周に高々 1 増えるので、足した後も sorted_end <= p < end = moves.len()。
        unsafe {
            let take = moves.get_unchecked(p).value >= limit;
            sorted_end += usize::from(take);
            let slot = std::hint::select_unpredictable(take, sorted_end, p);
            let current = to_bits(*moves.get_unchecked(p));
            let front = to_bits(*moves.get_unchecked(slot));
            write_bits(moves.get_unchecked_mut(p), front);
            write_bits(moves.get_unchecked_mut(slot), current);
        }
    }
    sort_descending(&mut moves[..=sorted_end]);
    sorted_end
}

/// 値の降順に並べる。同じ値の手は元の順を保つ。
#[inline]
fn sort_descending(moves: &mut [ExtMove]) {
    if moves.len() <= INSERTION_SORT_MAX {
        insertion_sort_descending(moves);
    } else if moves.len() > RANK_SORT_MAX || !sort_descending_by_rank(moves) {
        sort_descending_stable(moves);
    }
}

/// 値の降順に並べる。同じ値の手は元の順を保つ。
#[inline(always)]
fn insertion_sort_descending(moves: &mut [ExtMove]) {
    for i in 1..moves.len() {
        let tmp = moves[i];
        let mut q = i;
        while q > 0 && moves[q - 1].value < tmp.value {
            moves[q] = moves[q - 1];
            q -= 1;
        }
        moves[q] = tmp;
    }
}

/// 値の降順に並べる。同じ値の手は元の順を保つ。値が広すぎて並べられないときは何もせず `false` を返す。
///
/// 値と元の位置を 1 つの i32 に詰め、自分より大きいキーの数をそのまま行き先にする。
/// 値の大小による分岐が無く、比較は SIMD でまとめて進む。
#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
#[inline(never)]
fn sort_descending_by_rank(moves: &mut [ExtMove]) -> bool {
    const INDEX_BITS: u32 = RANK_INDEX_BITS;
    const VALUE_LIMIT: i32 = RANK_VALUE_LIMIT;
    let n = moves.len();
    assert!(n <= RANK_SORT_MAX);
    // 余りの升は最小値のままなので、どの手よりも前には数えられない。
    let mut keys = [i32::MIN; RANK_SORT_MAX];
    let mut copy = [ExtMove::new(Move::NONE, 0); RANK_SORT_MAX];
    copy[..n].copy_from_slice(moves);
    let mut too_wide = false;
    for (i, (key, ext)) in keys.iter_mut().zip(&*moves).enumerate() {
        too_wide |= !(-VALUE_LIMIT..VALUE_LIMIT).contains(&ext.value);
        *key = (ext.value << INDEX_BITS) | (RANK_SORT_MAX - 1 - i) as i32;
    }
    if too_wide {
        return false;
    }
    let copy = &copy[..n];
    match n {
        0..=16 => place_by_rank::<16>(&keys, copy, moves),
        17..=32 => place_by_rank::<32>(&keys, copy, moves),
        33..=64 => place_by_rank::<64>(&keys, copy, moves),
        65..=96 => place_by_rank::<96>(&keys, copy, moves),
        _ => place_by_rank::<RANK_SORT_MAX>(&keys, copy, moves),
    }
    true
}

/// 値の降順に並べる。同じ値の手は元の順を保つ。値が広すぎて並べられないときは何もせず `false` を返す。
///
/// キーの作り方と行き先の決め方は AVX-512 の無い CPU 用と同じ。キーを 16 個ずつ作って 16 個ずつ
/// 読むので、細かく書いた直後に広く読む待ちが無い。
#[cfg(all(target_arch = "x86_64", target_feature = "avx512f"))]
#[inline(never)]
fn sort_descending_by_rank(moves: &mut [ExtMove]) -> bool {
    use std::arch::x86_64::*;
    const LANES: usize = 16;
    const BLOCKS: usize = RANK_SORT_MAX / LANES;

    /// # Safety
    /// `keys` の先頭 `B` 個と `copy` の先頭 `moves.len()` 手が書いてあり、`moves` より後ろの
    /// キーは最小値であること。
    #[inline(always)]
    unsafe fn place<const B: usize>(
        keys: &[MaybeUninit<__m512i>; BLOCKS],
        copy: &[MaybeUninit<__m512i>; 2 * BLOCKS],
        moves: &mut [ExtMove],
    ) {
        let each_key = keys.as_ptr().cast::<i32>();
        let each_copy = copy.as_ptr().cast::<ExtMove>();
        // SAFETY: 読む範囲は呼び出し側が書いてある。自分より大きいキーは残りの手の中にしか
        // 無いので、行き先は moves.len() 未満。キーは互いに異なるので、行き先は重ならない。
        unsafe {
            let others: [__m512i; B] = std::array::from_fn(|b| keys[b].assume_init());
            for i in 0..moves.len() {
                let key = _mm512_set1_epi32(*each_key.add(i));
                let mut rank = 0;
                for other in others {
                    rank += _mm512_cmpgt_epi32_mask(other, key).count_ones() as usize;
                }
                *moves.get_unchecked_mut(rank) = *each_copy.add(i);
            }
        }
    }

    let n = moves.len();
    assert!(n <= RANK_SORT_MAX);
    let mut keys = [MaybeUninit::<__m512i>::uninit(); BLOCKS];
    let mut copy = [MaybeUninit::<__m512i>::uninit(); 2 * BLOCKS];
    let blocks = n.div_ceil(LANES);
    let mut too_wide = 0;
    // SAFETY: 列の外の lane は mask で外すので読まない (外した lane の番地は触れても例外にならない)。
    // ExtMove は手・値の順に 4 byte ずつ並ぶので、奇数番目の i32 が値になる。
    unsafe {
        let value_lanes =
            _mm512_setr_epi32(1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31);
        let positions = _mm512_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
        for (block, key_block) in keys.iter_mut().enumerate().take(blocks) {
            let start = block * LANES;
            let live = u16::MAX >> LANES.saturating_sub(n - start);
            let source = moves.as_ptr().wrapping_add(start).cast::<i64>();
            let low = _mm512_maskz_loadu_epi64(live as u8, source);
            let high = _mm512_maskz_loadu_epi64((live >> 8) as u8, source.wrapping_add(LANES / 2));
            copy[2 * block].write(low);
            copy[2 * block + 1].write(high);
            let values = _mm512_permutex2var_epi32(low, value_lanes, high);
            too_wide |= _mm512_mask_cmpge_epu32_mask(
                live,
                _mm512_add_epi32(values, _mm512_set1_epi32(RANK_VALUE_LIMIT)),
                _mm512_set1_epi32(2 * RANK_VALUE_LIMIT),
            );
            let last = _mm512_set1_epi32((RANK_SORT_MAX - 1 - start) as i32);
            // 列の外は最小値にして、どの手よりも前には数えられないようにする。
            key_block.write(_mm512_mask_or_epi32(
                _mm512_set1_epi32(i32::MIN),
                live,
                _mm512_slli_epi32::<RANK_INDEX_BITS>(values),
                _mm512_sub_epi32(last, positions),
            ));
        }
    }
    if too_wide != 0 {
        return false;
    }
    // SAFETY: 上のループが先頭 blocks 個のキーと n 手の写しを書いた。B は blocks 以下にしないと
    // 書いていないキーを読むので、塊の数ごとに分ける。
    unsafe {
        match blocks {
            0 => {}
            1 => place::<1>(&keys, &copy, moves),
            2 => place::<2>(&keys, &copy, moves),
            3 => place::<3>(&keys, &copy, moves),
            4 => place::<4>(&keys, &copy, moves),
            5 => place::<5>(&keys, &copy, moves),
            6 => place::<6>(&keys, &copy, moves),
            7 => place::<7>(&keys, &copy, moves),
            _ => place::<BLOCKS>(&keys, &copy, moves),
        }
    }
    true
}

/// `copy` の各手を、先頭 `N` 個のキーのうち自分より大きいものの数の位置へ書く。
///
/// 比較する数を定数にすると、端数の処理の無い SIMD のループになる。
#[cfg(not(all(target_arch = "x86_64", target_feature = "avx512f")))]
#[inline(always)]
fn place_by_rank<const N: usize>(
    keys: &[i32; RANK_SORT_MAX],
    copy: &[ExtMove],
    moves: &mut [ExtMove],
) {
    let others: &[i32; N] = keys[..N].try_into().expect("N <= RANK_SORT_MAX");
    for (&key, ext) in keys.iter().zip(copy) {
        let rank: i32 = others.iter().map(|&other| i32::from(other > key)).sum();
        moves[rank as usize] = *ext;
    }
}

/// 値の降順に並べる。同じ値の手は元の順を保つ (挿入ソートと同じ並びになる)。
///
/// 順位で並べられる長さの塊に区切って並べ、前から順に併合する。
/// 生成手数の上限では塊が数個なので、併合を木の形に組まなくても手の移動はほとんど増えない。
///
/// 作業用の配列を持つので、呼び出し元のフレームに展開させない
/// (短い列の経路と、探索の再帰のフレームを大きくしないため)。
#[inline(never)]
fn sort_descending_stable(moves: &mut [ExtMove]) {
    let mut right = [ExtMove::new(Move::NONE, 0); RANK_SORT_MAX];
    let mut start = 0;
    while start < moves.len() {
        let end = moves.len().min(start + RANK_SORT_MAX);
        let block = &mut moves[start..end];
        if !sort_descending_by_rank(block) {
            insertion_sort_descending(block);
        }
        if start > 0 {
            let right = &mut right[..block.len()];
            right.copy_from_slice(block);
            merge_right_descending(&mut moves[..end], right);
        }
        start = end;
    }
}

/// 降順に並んだ `moves` の前側と `right` を、`moves` の全体へ安定に併合する。
///
/// `moves` の末尾の `right.len()` 個は上書きしてよい領域。後ろから埋めるので、
/// 前側のまだ読んでいない手を壊さず、`right` が尽きた時点で残りは正しい位置にある。
#[inline(always)]
fn merge_right_descending(moves: &mut [ExtMove], right: &[ExtMove]) {
    let mut j = right.len();
    for k in (0..moves.len()).rev() {
        // 書く位置が k のとき、右は j 手、前側は k + 1 - j 手残っている。
        if j == 0 || k < j {
            break;
        }
        let l = moves[k - j];
        let r = right[j - 1];
        // 同じ値なら右の手が後ろ。どちらを取るかは予測できないので、分岐にさせない。
        let take_right = r.value <= l.value;
        moves[k] = std::hint::select_unpredictable(take_right, r, l);
        j -= usize::from(take_right);
    }
    moves[..j].copy_from_slice(&right[..j]);
}

/// 駒の価値（MVV用）
#[inline(always)]
pub(crate) fn piece_value(pc: Piece) -> i32 {
    // 表は 32 要素なので、& 31 で添字が必ず範囲内に収まる (境界検査を残さない)。
    PIECE_VALUES[pc.index() & 31]
}

/// 駒 (先後つき) ごとの価値。駒なしは 0。
const PIECE_VALUES: [i32; 32] = {
    use PieceType::*;
    let by_type = [
        (Pawn, 90),
        (Lance, 315),
        (Knight, 405),
        (Silver, 495),
        (Gold, 540),
        (ProPawn, 540),
        (ProLance, 540),
        (ProKnight, 540),
        (ProSilver, 540),
        (Bishop, 855),
        (Rook, 990),
        (Horse, 945),
        (Dragon, 1395),
        (King, 15000),
    ];
    let mut table = [0; 32];
    let mut i = 0;
    while i < by_type.len() {
        table[by_type[i].0 as usize] = by_type[i].1;
        table[by_type[i].0 as usize + 16] = by_type[i].1;
        i += 1;
    }
    table
};

// =============================================================================
// テスト
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::types::{ContHistKey, init_stack_array};

    use crate::types::Square;

    /// MovePicker は共有履歴を読むだけなので、テスト間で 1 つを使い回す。
    fn shared() -> &'static SharedHistories {
        static SHARED: std::sync::OnceLock<SharedHistories> = std::sync::OnceLock::new();
        SHARED.get_or_init(|| SharedHistories::new(1))
    }

    /// 1 手前から順に `keys` を置いた探索スタック。`ply` はキーの数にそろえて使う。
    fn stack_with_keys(keys: &[ContHistKey]) -> StackArray {
        let mut stack = init_stack_array();
        for (i, &key) in keys.iter().rev().enumerate() {
            stack[i].cont_hist_key = Some(key);
        }
        stack
    }

    fn all_moves(
        mut picker: MovePicker,
        pos: &Position,
        history: &HistoryTables,
        stack: &StackArray,
    ) -> Vec<Move> {
        std::iter::from_fn(|| {
            let mv = picker.next_move(pos, history, shared(), stack);
            mv.is_some().then_some(mv)
        })
        .collect()
    }

    #[test]
    fn continuation_keys_are_read_from_their_own_ply() {
        let mut pos = Position::new();
        pos.set_hirate();
        let target = pos.to_move(Move::from_usi("2g2f").unwrap()).unwrap();
        let rook = Piece::new(Color::White, PieceType::Rook);
        let keys: [ContHistKey; 6] = std::array::from_fn(|i| {
            ContHistKey::new(i % 2 == 0, i % 3 == 0, rook, Square::from_u8(i as u8).unwrap())
        });
        let stack = stack_with_keys(&keys);
        let first = |history: &HistoryTables, ply| {
            all_moves(MovePicker::new(&pos, Move::NONE, 1, ply, false), &pos, history, &stack)[0]
        };
        assert_ne!(first(&HistoryTables::new_boxed(), 6), target);
        for (i, key) in keys.iter().enumerate() {
            let back = i + 1;
            let mut history = HistoryTables::new_boxed();
            history.continuation_history[key.in_check as usize][key.capture as usize]
                .get_table_mut(key.piece, key.to)
                .update(target.moved_piece_after(), target.to(), 10000);
            assert_eq!(first(&history, 6) == target, back != 5, "{back} 手前");
        }
    }

    #[test]
    fn test_tt_stage_rejects_dead_pieces_but_keeps_legal_non_promotions() {
        for (sfen, usi, accepted) in [
            ("4k4/9/9/9/9/9/9/9/4K4 b P 1", "P*4a", false),
            ("4k4/5P3/9/9/9/9/9/9/4K4 b - 1", "4b4a", false),
            ("4k4/9/9/5P3/9/9/9/9/4K4 b - 1", "4d4c", true),
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let tt_move = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            for all in [false, true] {
                let main = MovePicker::new(&pos, tt_move, 1, 0, all);
                assert_eq!(
                    main.stage,
                    if accepted {
                        Stage::MainTT
                    } else {
                        Stage::CaptureInit
                    }
                );
                let qsearch = MovePicker::new(&pos, tt_move, DEPTH_QS, 0, all);
                assert_eq!(
                    qsearch.stage,
                    if accepted {
                        Stage::QSearchTT
                    } else {
                        Stage::QCaptureInit
                    }
                );
            }
        }
    }

    fn assert_picker_moves_pseudo_legal(
        mut picker: MovePicker,
        pos: &Position,
        history: &HistoryTables,
        stack: &StackArray,
    ) {
        let initial_stage = picker.stage;
        loop {
            let mv = picker.next_move(pos, history, shared(), stack);
            if mv.is_none() {
                break;
            }
            assert!(
                pos.pseudo_legal(mv),
                "pseudo-legal でない手 {}: stage={initial_stage:?} tt={} all={} sfen={}",
                mv.to_usi(),
                picker.tt_move.to_usi(),
                picker.generate_all_legal_moves,
                pos.to_sfen()
            );
        }
    }

    #[test]
    fn random_playouts_only_yield_pseudo_legal_moves() {
        use crate::movegen::{MoveList, generate_legal_all};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let history = HistoryTables::new_boxed();
        let stack = init_stack_array();
        // 平手、合駒可能な王手、両王手、不成、後手番の駒打ちから手順を広げる。
        for sfen in [
            None,
            Some("k8/9/9/9/4r4/9/9/9/4K4 b RBGSNLP 1"),
            Some("k8/9/9/9/4r4/9/2b6/9/4K4 b GSNLP 1"),
            Some("k8/5P3/3NL4/9/9/9/9/9/4K4 b RBGSNLP 1"),
            Some("4k4/9/9/4p4/4P4/9/9/9/4K4 w RBGSNLPrbgsnlp 1"),
        ] {
            for seed in [0x5EED_u64, 0xCAFE] {
                let mut rng = Xoshiro256PlusPlus::seed_from_u64(seed);
                let mut pos = Position::new();
                if let Some(sfen) = sfen {
                    pos.set_sfen(sfen).unwrap();
                } else {
                    pos.set_hirate();
                }

                for ply in 0..128 {
                    let mut legal = MoveList::new();
                    generate_legal_all(&pos, &mut legal);
                    let next = if legal.is_empty() {
                        Move::NONE
                    } else {
                        legal.at(rng.random_range(0..legal.len()))
                    };
                    // 捕獲がある局面では ProbCut の TT 段階も通す。
                    let valid_tt =
                        legal.iter().copied().find(|&mv| pos.capture_stage(mv)).unwrap_or(next);
                    // 自玉の同一升への移動は、升と駒情報が有効でも必ず不正になる。
                    let king = pos.king_square(pos.side_to_move());
                    let garbage_tt =
                        Move::new_move_with_piece(king, king, false, pos.piece_on(king));
                    assert!(!pos.pseudo_legal(garbage_tt));

                    for all in [false, true] {
                        for tt in [Move::NONE, valid_tt, garbage_tt] {
                            for depth in [6, DEPTH_QS] {
                                assert_picker_moves_pseudo_legal(
                                    MovePicker::new(&pos, tt, depth, ply, all),
                                    &pos,
                                    &history,
                                    &stack,
                                );
                            }
                            let picker = if pos.in_check() {
                                MovePicker::new_evasions(&pos, tt, ply, all)
                            } else {
                                MovePicker::new_probcut(&pos, tt, Value::ZERO, ply, all)
                            };
                            assert_picker_moves_pseudo_legal(picker, &pos, &history, &stack);
                        }
                    }

                    if next.is_none() {
                        break;
                    }
                    let gives_check = pos.gives_check(next);
                    pos.do_move(next, gives_check);
                }
            }
        }
    }

    /// 静かな手の生成順と点数を、`GenType::Quiets` の順に 1 手ずつ表を引いた値と比べる。
    #[test]
    fn quiet_moves_and_scores_match_per_move_lookup() {
        use crate::position::playout_test_support::RandomPlayout;
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x9_1E7);
        let mut history = HistoryTables::new_boxed();
        let shared = SharedHistories::new(1);
        // 6 つの手前の手に別々の表を割り当て、取り違えを点数の差にする。
        let keys: [ContHistKey; 6] = std::array::from_fn(|i| {
            let to = Square::from_u8(i as u8 * 13).unwrap();
            ContHistKey::new(i % 2 == 0, i % 3 == 0, Piece::W_GOLD, to)
        });
        let mut checks = [0; 2];
        let mut drops = [0; 2];
        for index in 0..24 {
            let mut playout = RandomPlayout::new(0x51_C0_7E, index);
            for ply in 0..160 {
                let pos = &playout.pos;
                if !pos.in_check() {
                    let us = pos.side_to_move();
                    for all in [false, true] {
                        let ply = ply % (LOW_PLY_HISTORY_SIZE as i32 + 2);
                        // 開始局面より前の段は、手が無いことを表すキーで採点される。
                        let mut stack = init_stack_array();
                        let keys: [ContHistKey; 6] = std::array::from_fn(|i| {
                            let Some(at) = (ply as usize).checked_sub(i + 1) else {
                                return ContHistKey::null_sentinel();
                            };
                            stack[at].cont_hist_key = Some(keys[i]);
                            keys[i]
                        });
                        let mut picker = MovePicker::new(pos, Move::NONE, 3, ply, all);
                        picker.init_captures(pos, &history);
                        let start = picker.end_captures;
                        let gen_type = if all {
                            GenType::QuietsAll
                        } else {
                            GenType::Quiets
                        };
                        let mut expected = ExtMoveBuffer::new();
                        generate_with_type(pos, gen_type, &mut expected, None);
                        let pawn_idx = shared.pawn_history_index(pos.pawn_key());
                        for ext in expected.as_mut_slice() {
                            let (m, pc, to) = (ext.mv, ext.mv.moved_piece_after(), ext.mv.to());
                            let mut bonus = || rng.random_range(-7000..7000);
                            history.main_history.update(us, m, bonus());
                            shared.update_pawn_history(pawn_idx, pc, to, bonus());
                            for key in keys {
                                history.continuation_history[key.in_check as usize]
                                    [key.capture as usize]
                                    .get_table_mut(key.piece, key.to)
                                    .update(pc, to, bonus());
                            }
                            if ply < LOW_PLY_HISTORY_SIZE as i32 {
                                history.low_ply_history.update(ply as usize, m, bonus());
                            }
                        }
                        for ext in expected.as_mut_slice() {
                            let (m, pc, to) = (ext.mv, ext.mv.moved_piece_after(), ext.mv.to());
                            ext.value = 2 * history.main_history.get(us, m) as i32
                                + 2 * shared.pawn_history(pawn_idx, pc, to) as i32;
                            for i in [0, 1, 2, 3, 5] {
                                let key = keys[i];
                                ext.value += history.continuation_history[key.in_check as usize]
                                    [key.capture as usize]
                                    .get_table(key.piece, key.to)
                                    .get(pc, to)
                                    as i32;
                            }
                            if pos.check_squares(pc.piece_type()).contains(to)
                                && pos.see_ge(m, Value::new(-75))
                            {
                                ext.value += 16384;
                                checks[usize::from(m.is_drop())] += 1;
                            }
                            if ply < LOW_PLY_HISTORY_SIZE as i32 {
                                let low = history.low_ply_history.get(ply as usize, m) as i32;
                                ext.value += 8 * low / (1 + ply);
                            }
                            drops[us.index()] += usize::from(m.is_drop());
                        }
                        let count = expected.len();
                        partial_insertion_sort(expected.as_mut_slice(), count, -3560 * 3);

                        picker.init_quiets(pos, &history, &shared, &stack);
                        let pairs = |moves: &[ExtMove]| {
                            moves.iter().map(|m| (m.mv.raw32(), m.value)).collect::<Vec<_>>()
                        };
                        assert_eq!(
                            pairs(&picker.moves.as_slice()[start..]),
                            pairs(expected.as_slice()),
                            "ply={ply} all={all} {}",
                            pos.to_sfen()
                        );
                    }
                }
                if playout.step().is_none() {
                    break;
                }
            }
        }
        assert!(checks.iter().all(|&n| n > 100), "[盤上, 駒打ち] の王手 = {checks:?}");
        assert!(drops.iter().all(|&n| n > 1000), "[先手, 後手] の駒打ち = {drops:?}");
    }

    /// 先頭から 1 手ずつ挿入する部分挿入ソート。同じ値の手と limit 未満の手を含む並び順の基準。
    fn partial_insertion_sort_reference(moves: &mut [ExtMove], end: usize, limit: i32) -> usize {
        if end <= 1 {
            return 0;
        }
        let mut sorted_end = 0;
        for p in 1..end {
            let tmp = moves[p];
            if tmp.value >= limit {
                sorted_end += 1;
                moves[p] = moves[sorted_end];
                let mut q = sorted_end;
                while q > 0 && moves[q - 1].value < tmp.value {
                    moves[q] = moves[q - 1];
                    q -= 1;
                }
                moves[q] = tmp;
            }
        }
        sorted_end
    }

    #[test]
    fn partial_sort_matches_insertion_sort_order() {
        use rand::{RngCore, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x50_27);
        for round in 0..4000 {
            // 並べ方と比較する数が切り替わる手数の前後を必ず通す。
            let len = match round % 16 {
                0 => INSERTION_SORT_MAX,
                1 => INSERTION_SORT_MAX + 1,
                2 => crate::movegen::MAX_MOVES,
                3 => crate::movegen::MAX_MOVES + 1,
                6 => 16,
                7 => 17,
                8 => RANK_SORT_MAX,
                9 => RANK_SORT_MAX + 1,
                4 | 5 => (rng.next_u32() % 130) as usize + 400,
                _ => (rng.next_u32() % 130) as usize,
            };
            // 3 回に 1 回は列の途中までを対象にする (残りは動かさない)。
            let end = if round % 3 == 0 {
                len - (rng.next_u32() as usize % (len + 1))
            } else {
                len
            };
            // 同じ値が多い場合と、i32 の端の値を含む場合の両方を作る。
            let spread = [3u32, 40, 100_000, u32::MAX][round % 4];
            let mut moves: Vec<_> = (0..len)
                .map(|i| {
                    let value = match rng.next_u32() % 50 {
                        0 => i32::MIN,
                        1 => i32::MAX,
                        _ => ((rng.next_u32() % spread) as i32).wrapping_sub((spread / 2) as i32),
                    };
                    ExtMove::new(Move::from_u16(i as u16 + 1), value)
                })
                .collect();
            let limit = match round % 5 {
                0 => i32::MIN,
                1 => i32::MAX,
                _ => ((rng.next_u32() % spread) as i32).wrapping_sub((spread / 2) as i32),
            };
            let mut expected = moves.clone();
            let expected_end = partial_insertion_sort_reference(&mut expected, end, limit);
            let sorted_end = partial_insertion_sort(&mut moves, end, limit);
            assert_eq!(sorted_end, expected_end);
            let pairs =
                |m: &[ExtMove]| m.iter().map(|m| (m.mv.to_u32(), m.value)).collect::<Vec<_>>();
            assert_eq!(pairs(&moves), pairs(&expected), "len={len} end={end} limit={limit}");
        }
    }

    #[test]
    fn stable_sort_matches_std_at_every_length() {
        use rand::{RngCore, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(600);
        let pairs = |m: &[ExtMove]| m.iter().map(|m| (m.mv.to_u32(), m.value)).collect::<Vec<_>>();
        for len in 0..=600usize {
            // 0 は全部同じ値、u32::MAX は順位で並べられない広さの値になる。
            for spread in [0, 1, 3, 40, 500_000, u32::MAX] {
                let mut moves: Vec<_> = (0..len)
                    .map(|i| {
                        let offset = (u64::from(rng.next_u32()) % (u64::from(spread) + 1)) as u32;
                        let value = offset.wrapping_sub(spread / 2) as i32;
                        ExtMove::new(Move::from_u16(i as u16 + 1), value)
                    })
                    .collect();
                let mut expected = moves.clone();
                expected.sort_by_key(|m| std::cmp::Reverse(m.value));
                // 並べ終えた列と逆順の列は、併合で片側だけが先に尽きる。
                let sorted = expected.clone();
                let reversed: Vec<_> = expected.iter().rev().copied().collect();
                sort_descending_stable(&mut moves);
                assert_eq!(pairs(&moves), pairs(&expected), "len={len} spread={spread}");
                for mut input in [sorted, reversed] {
                    let mut expected = input.clone();
                    expected.sort_by_key(|m| std::cmp::Reverse(m.value));
                    sort_descending_stable(&mut input);
                    assert_eq!(pairs(&input), pairs(&expected), "len={len} spread={spread}");
                }
            }
            // 広すぎる値が 1 手だけあると、その塊だけ並べ方が変わる。
            if len > 0 {
                let mut moves: Vec<_> = (0..len)
                    .map(|i| {
                        let value = (rng.next_u32() % 9) as i32;
                        ExtMove::new(Move::from_u16(i as u16 + 1), value)
                    })
                    .collect();
                moves[rng.next_u32() as usize % len].value =
                    [i32::MIN, i32::MAX][rng.next_u32() as usize % 2];
                let mut expected = moves.clone();
                expected.sort_by_key(|m| std::cmp::Reverse(m.value));
                sort_descending_stable(&mut moves);
                assert_eq!(pairs(&moves), pairs(&expected), "len={len}");
            }
        }
    }

    #[test]
    fn check_square_table_matches_position() {
        let mut pos = Position::new();
        for sfen in [
            crate::position::SFEN_HIRATE,
            "4k4/9/9/9/4B4/9/9/9/4K4 b RGrb4s4n4l18p3g 1",
            "8k/9/9/9/9/9/9/9/K8 w RB2G2S2N2Lrb2g2s2n2l18p 1",
        ] {
            pos.set_sfen(sfen).unwrap();
            let table = CheckSquareTable::new(&pos);
            for pt in (1..=PieceType::NUM as u8).filter_map(PieceType::from_u8) {
                for sq in Square::all() {
                    let expected = pos.check_squares(pt).contains(sq);
                    for color in [Color::Black, Color::White] {
                        assert_eq!(
                            table.contains(Piece::make(color, pt), sq),
                            expected,
                            "{pt:?} {sq:?}"
                        );
                    }
                }
            }
        }
    }
}
