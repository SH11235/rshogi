//! Alpha-Beta探索の実装
//!
//! Alpha-Beta探索。
//! - Principal Variation Search (PVS)
//! - 静止探索 (Quiescence Search)
//! - 各種枝刈り: NMP, LMR, Futility, Razoring, SEE, Singular Extension

use std::ptr::NonNull;
use std::sync::Arc;

#[cfg(feature = "search-pass-rules")]
use crate::eval::evaluate_pass_rights;
use crate::eval::{EvalHash, get_scaled_pass_move_bonus};
use crate::nnue::get_network;
use crate::nnue::search_evaluator::SearchEvaluator;
use crate::position::Position;
use crate::search::PieceToHistory;
use crate::tt::{TTWriter, TranspositionTable};
use crate::types::{
    Bound, Color, DEPTH_QS, Depth, EnteringKingRule, MAX_PLY, Move, Piece, PieceType,
    RepetitionState, Square, Value,
};

use super::history::{
    CORRECTION_HISTORY_LIMIT, CorrectionPieceToHistory, HistoryCell, HistoryTables,
    LOW_PLY_HISTORY_SIZE, continuation_history_bonus_with_offset, continuation_history_weight,
    low_ply_history_bonus, pawn_history_bonus, stat_bonus, stat_malus,
};
use super::movepicker::piece_value;
#[cfg(target_os = "linux")]
use super::numa::NumaNetwork;
use super::types::{
    ContHistKey, NodeType, PvTable, RootMoves, SEARCHED_MOVES_CAPACITY, STACK_SIZE,
    SearchedMoveList, StackArray, draw_value, init_stack_array, value_from_tt, value_to_tt,
};
use super::{LimitsType, MovePicker, SearchTuneParams, SharedHistories, TimeManagement};

use super::eval_helpers::{
    compute_eval_context, correction_value, probe_transposition, static_eval_sum, tt_value_exceeds,
    update_correction_history,
};
use super::pruning::{
    step14_pruning, try_futility_pruning, try_null_move_pruning, try_probcut, try_razoring,
};
use super::qsearch::qsearch;
use super::search_helpers::{
    apply_quiet_decay, check_abort, clear_cont_history_for_null, cont_history_keys,
    cont_history_ptr, do_move_and_push, do_move_and_push_prefetched, move_order_hint,
    nnue_evaluate, nnue_pop, prefetch_child, save_move_order_hint, set_cont_history_for_move,
    take_prior_reduction, transposition_key,
};
#[cfg(feature = "tt-trace")]
use super::tt_sanity::{TtWriteTrace, helper_tt_write_enabled_for_depth, maybe_trace_tt_write};

// =============================================================================
// 定数
// =============================================================================

/// USI オプション `DrawValueBlack` のデフォルト値。
pub const DEFAULT_DRAW_VALUE_BLACK: i32 = -2;
/// USI オプション `DrawValueWhite` のデフォルト値。
pub const DEFAULT_DRAW_VALUE_WHITE: i32 = -2;

#[inline]
pub(super) fn draw_jitter(nodes: u64, tune_params: &SearchTuneParams) -> i32 {
    // 千日手盲点を避けるため、VALUE_DRAW(0) を ±1 にばらつかせる。
    let mask = tune_params.draw_jitter_mask.max(0) as u64;
    ((nodes & mask) as i32) + tune_params.draw_jitter_offset
}

/// 1回の root search 内で remaining depth が減らない edge が連鎖したとき、
/// 探索の進行性を回復する guard を発火させるか判定する。
#[inline]
pub(crate) fn should_activate_depth_liveness(
    nodes: u64,
    root_search_start_nodes: u64,
    nondecreasing_depth_run: i32,
    node_threshold: i32,
    run_threshold: i32,
) -> bool {
    node_threshold > 0
        && run_threshold > 0
        && nodes.saturating_sub(root_search_start_nodes) >= node_threshold as u64
        && nondecreasing_depth_run >= run_threshold
}

/// guard 発火後は、実際に指し手を進めた子探索の remaining depth を必ず1以上減らす。
#[inline]
pub(crate) fn enforce_decreasing_depth(
    depth: Depth,
    parent_depth: Depth,
    depth_liveness_active: bool,
) -> Depth {
    if depth_liveness_active {
        depth.min(parent_depth - 1)
    } else {
        depth
    }
}

#[inline]
/// 補正履歴を適用した静的評価に変換（詰みスコア領域に入り込まないようにクリップ）
pub(super) fn to_corrected_static_eval(unadjusted: Value, correction_value: i32) -> Value {
    let corrected = unadjusted.raw() + correction_value / 131_072;
    Value::new(corrected.clamp(Value::MATED_IN_MAX_PLY.raw() + 1, Value::MATE_IN_MAX_PLY.raw() - 1))
}

// =============================================================================
// ヒストリ更新ヘルパー
// =============================================================================

/// continuation historiesを更新
///
/// `base_ply`手目から見た過去1-6手との continuation history を更新する。
/// 王手中は最初の2手前のみ（`if (ss->inCheck && i > 2) break`）。
#[inline]
fn update_continuation_histories(
    h: &mut HistoryTables,
    stack: &StackArray,
    tune_params: &SearchTuneParams,
    base_ply: i32,
    in_check: bool,
    pc: Piece,
    to: Square,
    bonus: i32,
) {
    let max_ply_back = if in_check { 2 } else { 6 };
    for ply_back in 1..=6 {
        if ply_back > max_ply_back {
            continue;
        }
        let weight = continuation_history_weight(tune_params, ply_back);
        let target_ply = base_ply - ply_back as i32;
        if target_ply >= 0
            && let Some(key) = stack[target_ply as usize].cont_hist_key
        {
            // null move ply はスキップ
            // if (((ss - i)->currentMove).is_ok())
            // null move では cont_hist_key.piece == NONE（sentinel）
            if key.piece.is_none() {
                continue;
            }
            let in_check_idx = key.in_check as usize;
            let capture_idx = key.capture as usize;
            let weighted_bonus = continuation_history_bonus_with_offset(
                bonus * weight / 1024,
                ply_back,
                tune_params,
            );
            h.continuation_history[in_check_idx][capture_idx].update(
                key.piece,
                key.to,
                pc,
                to,
                weighted_bonus,
            );
        }
    }
}

/// 敵玉との相対位置で引く履歴を更新
#[inline]
fn update_king_relative_history(
    h: &mut HistoryTables,
    tune_params: &SearchTuneParams,
    pos: &Position,
    pc: Piece,
    to: Square,
    bonus: i32,
) {
    if tune_params.king_relative_history_weight != 0 {
        h.king_relative_history.update(pc, pos.king_square(!pc.color()), to, bonus);
    }
}

/// quiet手のhistoryを一括更新
///
/// MainHistory, LowPlyHistory, ContinuationHistory, PawnHistoryを更新する。
#[inline]
fn update_quiet_histories(
    h: &mut HistoryTables,
    shared: &SharedHistories,
    stack: &StackArray,
    tune_params: &SearchTuneParams,
    pos: &Position,
    ply: i32,
    in_check: bool,
    mv: Move,
    bonus: i32,
) {
    let us = pos.side_to_move();
    h.main_history.update(us, mv, bonus);

    if ply < LOW_PLY_HISTORY_SIZE as i32 {
        h.low_ply_history
            .update(ply as usize, mv, low_ply_history_bonus(bonus, tune_params));
    }

    let moved_pc = pos.moved_piece(mv);
    let cont_pc = if mv.is_promotion() {
        moved_pc.promote().unwrap_or(moved_pc)
    } else {
        moved_pc
    };
    let to = mv.to();
    update_king_relative_history(h, tune_params, pos, cont_pc, to, bonus);

    // update_continuation_histories に渡す前に 955/1024 を適用
    let cont_bonus = bonus * tune_params.continuation_history_multiplier / 1024;
    update_continuation_histories(h, stack, tune_params, ply, in_check, cont_pc, to, cont_bonus);

    let pawn_key_idx = shared.pawn_history_index(pos.pawn_key());
    shared.update_pawn_history(pawn_key_idx, cont_pc, to, pawn_history_bonus(bonus, tune_params));
}

/// LMR用のreduction配列
///
/// move_count が 64 を超える局面でも reduction が頭打ちにならないようにする。
type Reductions = [i32; crate::movegen::MAX_MOVES];

/// 指定係数で Reduction テーブルを構築する。
///
/// `coeff / 128.0 * ln(i)` で各エントリを計算。
pub(crate) fn build_reductions(coeff: i32) -> Box<Reductions> {
    let mut table: Box<Reductions> = vec![0i32; crate::movegen::MAX_MOVES]
        .into_boxed_slice()
        .try_into()
        .expect("size mismatch");
    let scale = coeff as f64 / 128.0;
    for (i, value) in table.iter_mut().enumerate().skip(1) {
        *value = (scale * (i as f64).ln()) as i32;
    }
    table
}

/// Reductionを取得
#[inline]
pub(crate) fn reduction(
    reductions: &Reductions,
    tune_params: &SearchTuneParams,
    imp: bool,
    depth: i32,
    move_count: i32,
    delta: i32,
    root_delta: i32,
) -> i32 {
    if depth <= 0 || move_count <= 0 {
        return 0;
    }

    let max_idx = (crate::movegen::MAX_MOVES as i32) - 1;
    let d = depth.clamp(1, max_idx) as usize;
    let mc = move_count.clamp(1, max_idx) as usize;
    let reduction_scale = reductions[d] * reductions[mc];
    let root_delta = root_delta.max(1);
    let delta = delta.max(0);

    // 1024倍スケールで返す。ttPv加算は呼び出し側で行う。
    reduction_scale - delta * tune_params.lmr_reduction_delta_scale / root_delta
        + (!imp as i32) * reduction_scale * tune_params.lmr_reduction_non_improving_mult
            / tune_params.lmr_reduction_non_improving_div.max(1)
        + tune_params.lmr_reduction_base_offset
}

// stats モジュールからマクロをインポート
#[cfg(feature = "search-stats")]
use super::stats::{STATS_MAX_DEPTH, SearchStats};
use super::stats::{inc_stat, inc_stat_by_depth};

/// 置換表プローブの結果をまとめたコンテキスト
///
/// TTプローブ後の即時カットオフ判定や、後続の枝刈りロジックで使用される。
/// probe が個別に書いたフィールドを幅の広いコピーで読み直さないよう、
/// 書き込み先と後続処理で使う値だけを保持する。
pub(super) struct TTContext<'a> {
    pub(super) key: u64,
    pub(super) writer: TTWriter<'a>,
    pub(super) depth: Depth,
    pub(super) bound: Bound,
    pub(super) eval: Value,
    pub(super) hit: bool,
    pub(super) mv: Move,
    pub(super) value: Value,
    pub(super) capture: bool,
}

/// 置換表プローブの結果（続行 or カットオフ）
pub(super) enum ProbeOutcome<'a> {
    /// 探索続行（TTContext付き）
    Continue(TTContext<'a>),
    /// 即時カットオフ値（ヒストリ更新用情報付き）
    Cutoff {
        value: Value,
        tt_move: Move,
        tt_capture: bool,
    },
}

/// 静的評価まわりの情報をまとめたコンテキスト
pub(super) struct EvalContext {
    /// TT境界情報で補正済みの評価値
    pub(super) eval: Value,
    /// 局面の静的評価
    pub(super) static_eval: Value,
    pub(super) unadjusted_static_eval: Value,
    pub(super) correction_value: i32,
    // 個別の bool store をまたぐ load を避けるため、両フラグを同じ u32 に保持する。
    flags: u32,
}

impl EvalContext {
    const IMPROVING: u32 = 1;
    const OPPONENT_WORSENING: u32 = 2;

    /// 評価値と局面の改善・悪化の判定をまとめる。
    #[inline]
    pub(super) fn new(
        eval: Value,
        static_eval: Value,
        unadjusted_static_eval: Value,
        correction_value: i32,
        improving: bool,
        opponent_worsening: bool,
    ) -> Self {
        Self {
            eval,
            static_eval,
            unadjusted_static_eval,
            correction_value,
            flags: (u32::from(improving) * Self::IMPROVING)
                | (u32::from(opponent_worsening) * Self::OPPONENT_WORSENING),
        }
    }

    /// 2手前と比較して局面が改善しているか。
    #[inline]
    pub(super) fn improving(&self) -> bool {
        self.flags & Self::IMPROVING != 0
    }

    /// 相手側の局面が悪化しているか。
    #[inline]
    pub(super) fn opponent_worsening(&self) -> bool {
        self.flags & Self::OPPONENT_WORSENING != 0
    }
}

/// Step14の枝刈り判定結果
pub(super) enum Step14Outcome {
    /// 枝刈りする（best_value を更新する場合のみ付随）
    Skip {
        best_value: Option<Value>,
        /// 静かな手の futility で落ちた
        quiet_futility: bool,
    },
    /// 続行し、lmr_depth を返す
    Continue,
}

/// 詰みを狙う探索では、王手でない手の縮約を 1/4 増やし、王手の縮約を 1/4 減らす。
#[inline(always)]
fn seek_mate_reduction(r: i32, gives_check: bool) -> i32 {
    if r > 0 {
        r + (if gives_check { -r } else { r }) / 4
    } else {
        r
    }
}

/// Futility判定に必要な情報をまとめたパラメータ
#[derive(Clone, Copy)]
pub(super) struct FutilityParams {
    pub(super) depth: Depth,
    pub(super) beta: Value,
    pub(super) static_eval: Value,
    pub(super) correction_value: i32,
    pub(super) improving: bool,
    pub(super) opponent_worsening: bool,
    pub(super) tt_hit: bool,
    pub(super) tt_move_exists: bool, // TT に手が保存されているか
    pub(super) tt_capture: bool,     // TT の手が駒取りか
    pub(super) tt_pv: bool,
    pub(super) in_check: bool,
}

/// Step14 の枝刈りに必要な文脈
pub(super) struct Step14Context<'a> {
    pub(super) pos: &'a Position,
    pub(super) mv: Move,
    pub(super) depth: Depth,
    pub(super) ply: i32,
    pub(super) best_value: Value,
    pub(super) in_check: bool,
    pub(super) gives_check: bool,
    pub(super) is_capture: bool,
    pub(super) lmr_depth: i32,
    pub(super) mover: Color,
    pub(super) cont_history_1: &'a PieceToHistory,
    pub(super) cont_history_2: &'a PieceToHistory,
    pub(super) static_eval: Value,
    pub(super) alpha: Value,
    pub(super) best_move: Move,           // !bestMove 判定用
    pub(super) pawn_history_index: usize, // pawnHistory用インデックス
    pub(super) follow_pv: bool,           // PV ライン追跡中か
    pub(super) pv_node: bool,             // PV ノードか
}

// =============================================================================
// SearchContext / SearchState
// =============================================================================

/// 探索中に変化しない共有データ
///
/// 探索の各ノードで共有される不変の参照群。
/// TimeManagement と LimitsType は可変アクセスが必要なため、別途引数として渡す。
pub struct SearchContext<'a> {
    /// 置換表への参照
    pub tt: &'a TranspositionTable,
    /// 評価ハッシュへの参照
    pub eval_hash: &'a EvalHash,
    /// 履歴テーブルへの参照（HistoryCell 経由でアクセス）
    pub history: &'a HistoryCell,
    /// スレッド間で共有する履歴
    pub shared: &'a SharedHistories,
    /// ContinuationHistoryのsentinel
    pub cont_history_sentinel: NonNull<PieceToHistory>,
    /// 全合法手生成フラグ
    pub generate_all_legal_moves: bool,
    /// 引き分けまでの最大手数
    pub max_moves_to_draw: i32,
    /// スレッドID（0=main）
    pub thread_id: usize,
    /// この探索でTT書き込みを許可するか
    pub allow_tt_write: bool,
    /// SPSA向け探索係数
    pub tune_params: &'a SearchTuneParams,
    /// LMR Reduction テーブルへの参照
    pub reductions: &'a Reductions,
    /// 千日手評価値テーブル（DrawValueBlack/DrawValueWhite）
    pub draw_value_table: [Value; 2],
    /// 入玉宣言勝ちルール（探索内の宣言勝ち判定に使う）
    pub entering_king_rule: EnteringKingRule,
}

/// Path tracking used only when the dynamic depth-liveness guard is enabled.
///
/// Keep this out of [`Stack`] so the existing hot stack layout is unchanged when the guard is
/// disabled. The state is allocated once per `go` only for a search without an interrupt budget
/// and with both thresholds non-zero.
pub(crate) struct DepthLivenessState {
    root_search_start_nodes: u64,
    active: bool,
    /// 次に entry する node を same-ply verification root として扱い、run 判定と
    /// enforcement から外す一回性マーク。NMP verification は excluded_move を
    /// 立てずに同一 ply を再探索するため、このマークが無いと実手 child と誤認され、
    /// 偽の非減少 edge カウントや verification depth への clamp が起きる。
    same_ply_verification_root: bool,
    search_entry_depth: [Depth; STACK_SIZE],
    nondecreasing_depth_run: [i32; STACK_SIZE],
}

impl DepthLivenessState {
    pub(crate) fn new() -> Self {
        Self {
            root_search_start_nodes: 0,
            active: false,
            same_ply_verification_root: false,
            search_entry_depth: [0; STACK_SIZE],
            nondecreasing_depth_run: [0; STACK_SIZE],
        }
    }

    /// Keep the tracking implementation out of the normal search hot path. Searches with an
    /// interrupt budget never allocate this state, so their per-node cost remains a single
    /// predictable `Option::None` branch in `search_node`.
    #[inline(never)]
    pub(crate) fn update_depth(
        &mut self,
        nodes: u64,
        mut depth: Depth,
        ply: i32,
        excluded_search: bool,
        node_threshold: i32,
        run_threshold: i32,
    ) -> Depth {
        // A legal move normally consumes one ply and therefore remaining depth must eventually
        // decrease. Multi-extension, negative LMR and full-depth re-search can all produce a
        // child depth >= its parent's depth. A long consecutive run of such edges is the common
        // liveness failure during search.
        //
        // Singular verification recurses at the same ply without making a move. It is a separate
        // search root for this purpose and must not be linked to the outer move path. NMP
        // verification does the same without setting excluded_move, so it is marked via
        // `same_ply_verification_root` instead (consumed exactly by this entry).
        let verification_root = std::mem::take(&mut self.same_ply_verification_root);
        let raw_depth = depth;
        let real_child = ply > 0 && !excluded_search && !verification_root;
        let parent_depth = if real_child {
            self.search_entry_depth[(ply - 1) as usize]
        } else {
            raw_depth
        };
        let raw_nondecreasing_depth_run = if real_child && raw_depth >= parent_depth {
            self.nondecreasing_depth_run[(ply - 1) as usize] + 1
        } else {
            0
        };

        if !self.active
            && should_activate_depth_liveness(
                nodes,
                self.root_search_start_nodes,
                raw_nondecreasing_depth_run,
                node_threshold,
                run_threshold,
            )
        {
            self.active = true;
        }

        if real_child {
            depth = enforce_decreasing_depth(depth, parent_depth, self.active);
        }

        let nondecreasing_depth_run = if real_child && depth >= parent_depth {
            self.nondecreasing_depth_run[(ply - 1) as usize] + 1
        } else {
            0
        };
        self.search_entry_depth[ply as usize] = depth;
        self.nondecreasing_depth_run[ply as usize] = nondecreasing_depth_run;
        depth
    }

    /// 直後の update_depth 1回だけを same-ply verification root として扱わせる。
    pub(crate) fn mark_same_ply_verification_root(&mut self) {
        self.same_ply_verification_root = true;
    }

    /// 同一 ply で再帰する verification search (SE / NMP) は当該 ply の追跡フィールドを
    /// 上書きするため、外側の move path に戻る前に snapshot を取り復元する。
    pub(crate) fn snapshot_ply(&self, ply: i32) -> (Depth, i32) {
        (
            self.search_entry_depth[ply as usize],
            self.nondecreasing_depth_run[ply as usize],
        )
    }

    pub(crate) fn restore_ply(&mut self, ply: i32, snapshot: (Depth, i32)) {
        let (search_entry_depth, nondecreasing_depth_run) = snapshot;
        self.search_entry_depth[ply as usize] = search_entry_depth;
        self.nondecreasing_depth_run[ply as usize] = nondecreasing_depth_run;
    }
}

/// 探索中に変化する状態
///
/// 各探索スレッドが持つ可変状態。
pub struct SearchState {
    /// 探索ノード数
    pub nodes: u64,
    /// 探索スタック
    pub stack: StackArray,
    /// ルートでのウィンドウ幅（beta - alpha）。LMRスケール用。
    pub root_delta: i32,
    /// 中断フラグ
    pub abort: bool,
    /// 選択的深さ
    pub sel_depth: i32,
    /// ルート深さ
    pub root_depth: Depth,
    /// この反復を詰みを狙う探索にするか (`SPSA_SEEK_MATE_THRESHOLD_BASE`)。
    pub seek_mate: bool,
    /// 動的depth-liveness guardのpath追跡。停止予算あり、または閾値0なら未確保。
    depth_liveness: Option<Box<DepthLivenessState>>,
    /// 完了済み深さ
    pub completed_depth: Depth,
    /// 最善手
    pub best_move: Move,
    /// 最善手変更カウンター（PV安定性判断用）
    pub best_move_changes: f64,
    /// Null Move Pruning の Verification Search 用フラグ
    pub nmp_min_ply: i32,
    /// ply ごとの、親ノードが変わってから兄弟ノードで null move が fail high した回数。
    /// hot な `Stack` の大きさを増やさないため別の配列に持つ。
    pub nmp_fail_high_count: [i32; STACK_SIZE],
    /// ply ごとの、根からその ply の手までの横の距離 (各手順の `max(0, ilog2(move_count) - 1)` の和)。
    pub lmr_laterality: [i32; STACK_SIZE],
    /// ply ごとの、本線として読んでいる手順の連鎖が最後に切れた ply。
    pub critical_ply: [i32; STACK_SIZE],
    /// ルート手
    pub root_moves: RootMoves,
    /// PV 三角配列（`Vec<Move>` のヒープ割り当て回避）
    pub pv_table: PvTable,
    /// 前回 iteration の PV ライン
    pub previous_pv: Vec<Move>,
    /// 探索中に使う重みと差分評価状態。
    pub(crate) evaluator: SearchEvaluator,

    /// check_abort呼び出しカウンター
    pub calls_cnt: i32,
    /// 探索統計（search-stats feature有効時のみ）
    #[cfg(feature = "search-stats")]
    pub stats: SearchStats,
    /// 探索中の局面の書き出し。main thread の探索中だけ `Search` から預かる。
    #[cfg(feature = "search-tree-sample")]
    pub(crate) tree_sampler: Option<Box<super::tree_sample::TreeSampler>>,
}

impl SearchState {
    /// 新しい SearchState を作成
    pub fn new() -> Self {
        Self {
            nodes: 0,
            stack: init_stack_array(),
            root_delta: 1,
            abort: false,
            sel_depth: 0,
            root_depth: 0,
            seek_mate: false,
            depth_liveness: None,
            completed_depth: 0,
            best_move: Move::NONE,
            best_move_changes: 0.0,
            nmp_min_ply: 0,
            nmp_fail_high_count: [0; STACK_SIZE],
            lmr_laterality: [0; STACK_SIZE],
            critical_ply: [0; STACK_SIZE],
            root_moves: RootMoves::new(),
            pv_table: PvTable::new(),
            previous_pv: Vec::new(),
            evaluator: SearchEvaluator::Uninitialized,
            calls_cnt: 0,
            #[cfg(feature = "search-stats")]
            stats: SearchStats::default(),
            #[cfg(feature = "search-tree-sample")]
            tree_sampler: None,
        }
    }
}

impl Default for SearchState {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchState {
    pub(crate) fn begin_depth_liveness_attempt(&mut self) {
        if let Some(liveness) = self.depth_liveness.as_mut() {
            liveness.root_search_start_nodes = self.nodes;
        }
    }

    pub(crate) fn depth_liveness_snapshot(&self, ply: i32) -> Option<(Depth, i32)> {
        self.depth_liveness.as_ref().map(|liveness| liveness.snapshot_ply(ply))
    }

    /// 直後に entry する same-ply verification search (NMP) を depth-liveness の
    /// run 判定・enforcement から外す。
    pub(crate) fn depth_liveness_mark_verification_root(&mut self) {
        if let Some(liveness) = self.depth_liveness.as_mut() {
            liveness.mark_same_ply_verification_root();
        }
    }

    pub(crate) fn depth_liveness_restore(&mut self, ply: i32, snapshot: Option<(Depth, i32)>) {
        if let (Some(liveness), Some(snapshot)) = (self.depth_liveness.as_mut(), snapshot) {
            liveness.restore_ply(ply, snapshot);
        }
    }

    #[cfg(test)]
    pub(crate) fn depth_liveness_is_enabled(&self) -> bool {
        self.depth_liveness.is_some()
    }

    /// search_node が node 入口で行う depth-liveness 追跡更新を、実手 child として
    /// テストから再現する (verification search の production 配線を検証する用途)。
    #[cfg(test)]
    pub(crate) fn depth_liveness_update_for_test(
        &mut self,
        depth: Depth,
        ply: i32,
        node_threshold: i32,
        run_threshold: i32,
    ) -> Depth {
        let nodes = self.nodes;
        self.depth_liveness
            .as_mut()
            .expect("depth liveness must be enabled")
            .update_depth(nodes, depth, ply, false, node_threshold, run_threshold)
    }

    #[cfg(test)]
    pub(crate) fn set_depth_liveness_active_for_test(&mut self, active: bool) {
        self.depth_liveness.as_mut().expect("depth liveness must be enabled").active = active;
    }

    #[cfg(test)]
    pub(crate) fn depth_liveness_is_active_for_test(&self) -> bool {
        self.depth_liveness.as_ref().is_some_and(|liveness| liveness.active)
    }

    /// 前回PVを更新し、確保済みの領域を再利用する。
    #[inline]
    pub fn set_previous_pv(&mut self, pv: &[Move]) {
        self.previous_pv.clear();
        self.previous_pv.extend_from_slice(pv);
    }

    /// 指定したroot候補のPVを、前回PVの確保領域を再利用して保存する。
    #[inline]
    fn set_previous_pv_from_root(&mut self, pv_idx: usize) {
        self.previous_pv.clone_from(&self.root_moves[pv_idx].pv);
    }

    #[inline]
    pub fn set_root_follow_pv(&mut self) {
        self.stack[0].follow_pv = true;
    }

    /// `ply` で `move_count` 番目に読む手の横の距離を記録する。
    #[inline]
    pub fn set_lmr_laterality(&mut self, ply: i32, move_count: i32) {
        let parent = if ply > 0 {
            self.lmr_laterality[(ply - 1) as usize]
        } else {
            0
        };
        let step = if move_count > 0 {
            (move_count.ilog2() as i32 - 1).max(0)
        } else {
            0
        };
        self.lmr_laterality[ply as usize] = parent + step;
    }

    /// 子ノードに本線の連鎖を引き継ぐか (`continues`)、子で切るかを渡す。
    #[inline]
    pub fn set_child_critical_ply(&mut self, parent_ply: i32, continues: bool) {
        let child = parent_ply + 1;
        self.critical_ply[child as usize] = if continues {
            self.critical_ply[parent_ply as usize]
        } else {
            child
        };
    }

    #[inline]
    pub fn set_child_follow_pv(&mut self, parent_ply: i32, mv: Move) {
        let parent_idx = parent_ply as usize;
        let child_idx = parent_idx + 1;
        let matches_previous =
            self.previous_pv.get(parent_idx).copied().is_some_and(|prev| prev == mv);
        self.stack[child_idx].follow_pv = self.stack[parent_idx].follow_pv && matches_previous;
    }
}

// =============================================================================
// SearchWorker
// =============================================================================

/// 探索用のワーカー状態
///
/// Workerはゲーム全体で再利用される。
/// 履歴統計は直接メンバとして保持し、usinewgameでクリア、goでは保持。
///
/// SearchContext（不変データ）と SearchState（可変状態）に分離された設計。
/// - Context用フィールド: tt, eval_hash, history, cont_history_sentinel, generate_all_legal_moves, max_moves_to_draw, thread_id
/// - State: 探索中に変化するフィールドを SearchState として保持
pub struct SearchWorker {
    // =========================================================================
    // Context用フィールド（探索中に変化しない）
    // =========================================================================
    /// 置換表への共有参照（Arc）
    pub tt: Arc<TranspositionTable>,

    /// 評価ハッシュへの共有参照（Arc）
    pub eval_hash: Arc<EvalHash>,

    /// 履歴/統計テーブル群（HistoryCell 経由でアクセス）
    pub history: Box<HistoryCell>,

    /// スレッド間で共有する履歴
    pub(super) shared_histories: Arc<SharedHistories>,

    /// ContinuationHistoryのsentinel
    pub cont_history_sentinel: NonNull<PieceToHistory>,

    /// ContinuationCorrectionHistoryのsentinel
    pub cont_correction_sentinel: NonNull<CorrectionPieceToHistory>,

    /// 全合法手生成フラグ
    pub generate_all_legal_moves: bool,

    /// 引き分けまでの最大手数
    pub max_moves_to_draw: i32,

    /// スレッドID（0=main）
    pub thread_id: usize,

    /// このワーカーでTT書き込みを許可するか
    pub allow_tt_write: bool,

    /// SPSA向け探索係数
    pub search_tune_params: SearchTuneParams,

    /// LMR Reduction テーブル（per-worker）
    pub reductions: Box<Reductions>,

    /// USI オプション `DrawValueBlack`。
    pub draw_value_black: i32,

    /// USI オプション `DrawValueWhite`。
    pub draw_value_white: i32,

    /// 千日手評価値テーブル（DrawValueBlack/DrawValueWhite）
    /// Color::Black = 0, Color::White = 1
    pub draw_value_table: [Value; 2],

    /// 入玉宣言勝ちルール
    pub entering_king_rule: EnteringKingRule,

    /// `NumaPolicy=auto` のとき、このスレッドの node に置いた重みの写し。
    #[cfg(target_os = "linux")]
    pub(super) numa_network: Option<NumaNetwork>,

    // =========================================================================
    // 探索状態（SearchState）
    // =========================================================================
    /// 探索中に変化する状態
    pub state: SearchState,
}

impl SearchWorker {
    /// root quiet手の statScore を計算する。
    ///
    /// root には直前の指し手がないため、継続履歴には番兵の値を2回加える。
    #[inline]
    fn root_quiet_stat_score(&self, mover: Color, mv: Move) -> i32 {
        let moved_piece = mv.moved_piece_after();
        let to_sq = mv.to();
        // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
        let main_hist =
            unsafe { self.history.as_ref_unchecked() }.main_history.get(mover, mv) as i32;
        // SAFETY:
        // - `cont_history_sentinel` は `SearchWorker::new()` で HistoryCell 内部テーブルを指して初期化される。
        // - HistoryCell の実体は SearchWorker のライフタイム中に再配置されない。
        // - ここでは読み取り専用で参照し、可変参照とは同時に保持しない。
        let cont_hist =
            unsafe { self.cont_history_sentinel.as_ref() }.get(moved_piece, to_sq) as i32;
        2 * main_hist + cont_hist + cont_hist
    }

    /// 新しいSearchWorkerを作成（isreadyまたは最初のgo時）
    ///
    /// 共有履歴はこの worker 専用 (1 スレッド分) のものを作る。
    pub fn new(
        tt: Arc<TranspositionTable>,
        eval_hash: Arc<EvalHash>,
        max_moves_to_draw: i32,
        thread_id: usize,
        search_tune_params: SearchTuneParams,
    ) -> Box<Self> {
        Self::new_with_shared(
            tt,
            eval_hash,
            Arc::new(SharedHistories::new_with_pawn_history_init(
                1,
                search_tune_params.pawn_history_init as i16,
            )),
            max_moves_to_draw,
            thread_id,
            search_tune_params,
        )
    }

    /// 共有履歴を指定して SearchWorker を作成する
    ///
    /// Box化してヒープに配置し、スタックオーバーフローを防ぐ。
    pub fn new_with_shared(
        tt: Arc<TranspositionTable>,
        eval_hash: Arc<EvalHash>,
        shared_histories: Arc<SharedHistories>,
        max_moves_to_draw: i32,
        thread_id: usize,
        search_tune_params: SearchTuneParams,
    ) -> Box<Self> {
        let history = HistoryCell::new_boxed_with_params(&search_tune_params);
        // HistoryCell経由でsentinelポインタを取得
        // SAFETY: 初期化時のみ使用、他の参照と同時保持しない
        let (cont_history_sentinel, cont_correction_sentinel) = {
            let h = unsafe { history.as_ref_unchecked() };
            (
                NonNull::from(h.continuation_history[0][0].get_table(Piece::NONE, Square::SQ_11)),
                NonNull::from(h.correction_history.continuation_table(Piece::NONE, Square::SQ_11)),
            )
        };

        let reductions = build_reductions(search_tune_params.lmr_table_coeff);
        let mut worker = Box::new(Self {
            tt,
            eval_hash,
            history,
            shared_histories,
            cont_history_sentinel,
            cont_correction_sentinel,
            generate_all_legal_moves: false,
            max_moves_to_draw,
            thread_id,
            allow_tt_write: true,
            search_tune_params,
            reductions,
            draw_value_black: DEFAULT_DRAW_VALUE_BLACK,
            draw_value_white: DEFAULT_DRAW_VALUE_WHITE,
            draw_value_table: [Value::ZERO; 2],
            entering_king_rule: EnteringKingRule::default(),
            #[cfg(target_os = "linux")]
            numa_network: None,
            state: SearchState::new(),
        });
        worker.reset_cont_history_ptrs();
        worker
    }

    /// SearchContext を作成
    ///
    /// 探索中に変化しない共有データへの参照をまとめる。
    #[inline]
    pub fn create_context(&self) -> SearchContext<'_> {
        SearchContext {
            tt: &self.tt,
            eval_hash: &self.eval_hash,
            history: &self.history,
            shared: &self.shared_histories,
            cont_history_sentinel: self.cont_history_sentinel,
            generate_all_legal_moves: self.generate_all_legal_moves,
            max_moves_to_draw: self.max_moves_to_draw,
            thread_id: self.thread_id,
            allow_tt_write: self.allow_tt_write,
            tune_params: &self.search_tune_params,
            reductions: &self.reductions,
            draw_value_table: self.draw_value_table,
            entering_king_rule: self.entering_king_rule,
        }
    }

    /// ルート局面の static_eval を初期化し、未補正評価値を返す。
    ///
    /// in-check ノードで参照される 2手前の static_evalを安定化するため、
    /// root 探索開始前に `stack[0].static_eval` を埋めておく。
    #[inline]
    /// ルート局面の static_eval を初期化し、(未補正評価値, correction_value) を返す。
    fn init_root_static_eval(&mut self, pos: &Position, root_in_check: bool) -> (Value, i32) {
        let unadjusted_static_eval = if root_in_check {
            Value::NONE
        } else {
            nnue_evaluate(&mut self.state, pos)
        };

        // correction_value は in_check に関わらず常に計算する。
        // LMR の r 計算で abs(correctionValue) / 30450 として使用されるため。
        let ctx = self.create_context();
        let corr = correction_value(&self.state, &ctx, pos, 0);

        let static_eval = if root_in_check || unadjusted_static_eval == Value::NONE {
            Value::NONE
        } else {
            #[cfg(not(feature = "search-pass-rules"))]
            let pass_rights_eval = Value::ZERO;
            #[cfg(feature = "search-pass-rules")]
            let pass_rights_eval = evaluate_pass_rights(pos, pos.game_ply() as u16);

            let decayed = apply_quiet_decay(pos, unadjusted_static_eval, &self.search_tune_params);
            to_corrected_static_eval(decayed, corr) + pass_rights_eval
        };
        self.state.stack[0].static_eval = static_eval;
        (unadjusted_static_eval, corr)
    }

    /// SearchState への可変参照を取得
    #[inline]
    pub fn state_mut(&mut self) -> &mut SearchState {
        &mut self.state
    }

    /// ルート手番に応じて千日手評価値テーブルを初期化する。
    ///
    /// - `us == BLACK` のとき `DrawValueBlack` を使用
    /// - `us == WHITE` のとき `DrawValueWhite` を使用
    /// - `drawValueTable[REPETITION_DRAW][us] = +draw_value`
    /// - `drawValueTable[REPETITION_DRAW][~us] = -draw_value`
    #[inline]
    fn init_draw_value_table(&mut self, us: Color) {
        let draw_value_option = if us == Color::Black {
            self.draw_value_black
        } else {
            self.draw_value_white
        };
        let dv = draw_value_option * Value::PAWN_VALUE / 100;
        self.draw_value_table[us as usize] = Value::new(dv);
        self.draw_value_table[(!us) as usize] = Value::new(-dv);
    }

    /// SearchState への参照を取得
    #[inline]
    pub fn state(&self) -> &SearchState {
        &self.state
    }

    /// 探索統計をリセット（search-stats feature有効時のみ）
    #[cfg(feature = "search-stats")]
    pub fn reset_stats(&mut self) {
        self.state.stats.reset();
    }

    /// 探索統計をリセット（search-stats feature無効時はno-op）
    #[cfg(not(feature = "search-stats"))]
    pub fn reset_stats(&mut self) {}

    /// 探索統計のレポートを取得（search-stats feature有効時のみ）
    #[cfg(feature = "search-stats")]
    pub fn get_stats_report(&self) -> String {
        self.state.stats.format_report()
    }

    /// 探索統計のレポートを取得（search-stats feature無効時は空文字列）
    #[cfg(not(feature = "search-stats"))]
    pub fn get_stats_report(&self) -> String {
        String::new()
    }

    fn reset_cont_history_ptrs(&mut self) {
        let sentinel = self.cont_history_sentinel;
        let correction_sentinel = self.cont_correction_sentinel;
        for stack in self.state.stack.iter_mut() {
            stack.cont_history_ptr = sentinel;
            stack.cont_correction_ptr = correction_sentinel;
        }
    }

    #[inline]
    pub(super) fn set_cont_history_for_move(
        &mut self,
        ply: i32,
        in_check: bool,
        capture: bool,
        piece: Piece,
        to: Square,
    ) {
        debug_assert!(ply >= 0 && (ply as usize) < STACK_SIZE, "ply out of bounds: {ply}");
        let in_check_idx = in_check as usize;
        let capture_idx = capture as usize;
        // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
        let (table, correction_table) = {
            let h = unsafe { self.history.as_ref_unchecked() };
            (
                NonNull::from(
                    h.continuation_history[in_check_idx][capture_idx].get_table(piece, to),
                ),
                NonNull::from(h.correction_history.continuation_table(piece, to)),
            )
        };
        self.state.stack[ply as usize].cont_history_ptr = table;
        self.state.stack[ply as usize].cont_correction_ptr = correction_table;
        self.state.stack[ply as usize].cont_hist_key =
            Some(ContHistKey::new(in_check, capture, piece, to));
    }

    #[inline]
    pub(super) fn clear_cont_history_for_null(&mut self, ply: i32) {
        self.state.stack[ply as usize].cont_history_ptr = self.cont_history_sentinel;
        self.state.stack[ply as usize].cont_correction_ptr = self.cont_correction_sentinel;
        self.state.stack[ply as usize].cont_hist_key = Some(ContHistKey::null_sentinel());
    }

    /// 読む重みの写しを差し替える。前の写しを持つ評価器の状態も捨て、古い写しを手放す。
    #[cfg(target_os = "linux")]
    pub(super) fn set_numa_network(&mut self, network: Option<NumaNetwork>) {
        let unchanged = match (&self.numa_network, &network) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.local, &b.local),
            (None, None) => true,
            _ => false,
        };
        if !unchanged {
            self.numa_network = network;
            self.state.evaluator = SearchEvaluator::Uninitialized;
        }
    }

    pub(super) fn update_search_tune_params(&mut self, params: SearchTuneParams) {
        if self.search_tune_params.lmr_table_coeff != params.lmr_table_coeff {
            self.reductions = build_reductions(params.lmr_table_coeff);
        }
        self.search_tune_params = params;
    }

    /// usinewgameで呼び出し：全履歴をクリア
    pub fn clear(&mut self) {
        // SAFETY: 探索開始前の初期化、他の参照と同時保持しない
        unsafe { self.history.as_mut_unchecked() }.clear_with_params(&self.search_tune_params);
        self.reductions = build_reductions(self.search_tune_params.lmr_table_coeff);
    }

    /// goで呼び出し：探索状態のリセット（履歴はクリアしない）
    pub fn prepare_search(&mut self, limits: &LimitsType) {
        self.state.nodes = 0;
        self.state.sel_depth = 0;
        self.state.root_depth = 0;
        self.state.seek_mate = false;
        self.state.depth_liveness = (!limits.has_interrupt_budget()
            && self.search_tune_params.depth_liveness_node_threshold > 0
            && self.search_tune_params.depth_liveness_run_threshold > 0)
            .then(|| Box::new(DepthLivenessState::new()));
        self.state.root_delta = 1;
        let resume = limits.analysis.as_ref().is_some_and(|run| run.resume);
        if !resume {
            self.state.completed_depth = 0;
            self.state.best_move = Move::NONE;
        }
        self.state.abort = false;
        self.state.best_move_changes = 0.0;
        self.state.nmp_min_ply = 0;
        if !resume {
            self.state.root_moves.clear();
            // 探索開始時に Stack を初期化し、
            // continuation history の番兵を入れ直す。持ち越すと、qsearch の 1 手詰めの保存が
            // 読む stack[ply].tt_pv などに前の探索の値が残り、置換表を通して木が変わる。
            self.state.stack = init_stack_array();
            self.reset_cont_history_ptrs();
        }
        // 探索統計をリセット（1回のgo毎にリセット）
        self.reset_stats();
        if !resume {
            // SAFETY: 探索開始前の初期化、他の参照と同時保持しない
            let history = unsafe { self.history.as_mut_unchecked() };
            history
                .low_ply_history
                .clear_with_init(self.search_tune_params.low_ply_history_init as i16);
            if self.search_tune_params.main_history_search_decay_num != 1024 {
                history
                    .main_history
                    .decay(self.search_tune_params.main_history_search_decay_num);
            }
        }
        #[cfg(target_os = "linux")]
        let network = NumaNetwork::select(self.numa_network.as_ref(), get_network());
        #[cfg(not(target_os = "linux"))]
        let network = get_network();
        self.state.evaluator.prepare(network);
        // check_abort頻度制御カウンターをリセット
        // これにより新しい探索開始時に即座に停止チェックが行われる
        self.state.calls_cnt = 0;
    }

    /// best_move_changes を半減（世代減衰）
    ///
    /// 反復深化の各世代終了時に呼び出して、
    /// 古い情報の重みを低くする
    pub fn decay_best_move_changes(&mut self) {
        self.state.best_move_changes /= 2.0;
    }

    /// 全合法手生成モードの設定
    pub fn set_generate_all_legal_moves(&mut self, flag: bool) {
        self.generate_all_legal_moves = flag;
    }

    // =========================================================================
    // NNUE ヘルパーメソッド（LayerStacks / HalfKP・HalfKaHmMerged の分岐を隠蔽）
    // =========================================================================

    /// NNUE アキュムレータスタックを pop
    #[inline]
    pub(super) fn nnue_pop(&mut self) {
        self.state.evaluator.pop();
    }

    /// 中断チェック
    /// 512回に1回だけ実際のチェックを行う
    #[inline]
    pub(super) fn check_abort(
        &mut self,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
    ) -> bool {
        // すでにabortフラグが立っている場合は即座に返す
        if self.state.abort {
            #[cfg(debug_assertions)]
            eprintln!("check_abort: abort flag already set");
            return true;
        }

        // 頻度制御：512回に1回だけ実際のチェックを行う
        self.state.calls_cnt -= 1;
        if self.state.calls_cnt > 0 {
            return false;
        }
        // カウンターをリセット
        self.state.calls_cnt = limits.stop_check_interval();

        time_manager.publish_nodes(self.state.nodes);
        // 外部からの停止要求
        if time_manager.stop_requested() {
            if self.thread_id == 0 {
                time_manager.trace_external_stop();
            }
            #[cfg(debug_assertions)]
            eprintln!("check_abort: stop requested");
            self.state.abort = true;
            return true;
        }

        if time_manager.node_limit_reached(limits, self.state.nodes) {
            #[cfg(debug_assertions)]
            eprintln!(
                "check_abort: node limit reached nodes={} limit={}",
                time_manager.budget_nodes(self.state.nodes),
                limits.nodes
            );
            self.state.abort = true;
            return true;
        }

        // 時間制限チェック（main threadのみ）
        // 2フェーズロジック
        if self.thread_id == 0 {
            // ponderhit フラグをポーリングし、検知したら通常探索へ切り替える
            if time_manager.take_ponderhit() {
                time_manager.on_ponderhit();
            }

            let elapsed = time_manager.elapsed();
            let elapsed_effective = time_manager.elapsed_from_ponderhit();
            #[cfg(feature = "search-updates")]
            time_manager.report_progress(self.state.root_depth, self.state.nodes, elapsed);

            // フェーズ1: search_end 設定済み → 即座に停止
            if !time_manager.is_pondering()
                && time_manager.search_end() > 0
                && elapsed >= time_manager.search_end()
            {
                time_manager.trace_timing("stop", "deadline", elapsed);
                #[cfg(debug_assertions)]
                eprintln!(
                    "check_abort: search_end reached elapsed={} search_end={}",
                    elapsed,
                    time_manager.search_end()
                );
                self.state.abort = true;
                return true;
            }

            // フェーズ2: search_end 未設定 → maximum超過 or stop_on_ponderhit で設定
            // ただし ponder 中は停止判定を行わない
            if !time_manager.is_pondering()
                && time_manager.search_end() == 0
                && limits.use_time_management()
                && (elapsed_effective > time_manager.maximum() || time_manager.stop_on_ponderhit())
            {
                time_manager.trace_timing(
                    "deadline_request",
                    if time_manager.stop_on_ponderhit() {
                        "ponderhit"
                    } else {
                        "maximum"
                    },
                    elapsed,
                );
                time_manager.set_search_end(elapsed);
                // 注: ここでは停止せず、次のチェックで秒境界で停止
            }
        }

        false
    }

    /// Step 19: PV search で qsearch に落ちそうな場合、TT手なら newDepth を最低1に引き上げ。
    /// search_root / search_root_for_pv の各 PV search パスで個別に呼ぶ必要がある。
    fn root_extend_new_depth(
        &self,
        mv: Move,
        tt_move_root: Move,
        tt_value_root: Value,
        tt_depth: Depth,
        new_depth: Depth,
    ) -> Depth {
        if mv == tt_move_root
            && ((tt_value_root != Value::NONE && tt_value_root.is_mate_score() && tt_depth > 0)
                || (tt_depth > 1 && self.state.root_depth > 8))
        {
            new_depth.max(1)
        } else {
            new_depth
        }
    }

    /// ルート探索
    pub(crate) fn search_root(
        &mut self,
        pos: &mut Position,
        mut depth: Depth,
        alpha: Value,
        beta: Value,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
    ) -> Value {
        #[cfg(feature = "allocation-stats")]
        let _allocation_scope =
            crate::allocation_stats::Scope::enter(crate::allocation_stats::Phase::Tree);
        if let Some(liveness) = self.state.depth_liveness.as_mut() {
            liveness.search_entry_depth[0] = depth;
            liveness.nondecreasing_depth_run[0] = 0;
        }

        // 千日手評価値テーブルの初期化
        self.init_draw_value_table(pos.side_to_move());

        self.state.root_delta = (beta.raw() - alpha.raw()).abs().max(1);

        let mut alpha = alpha;
        let mut best_value = Value::new(-32001);
        let root_in_check = pos.in_check();

        self.state.stack[0].in_check = root_in_check;
        self.state.set_previous_pv_from_root(0);
        self.state.set_root_follow_pv();
        self.state.stack[0].cont_history_ptr = self.cont_history_sentinel;
        self.state.stack[0].cont_correction_ptr = self.cont_correction_sentinel;
        self.state.stack[0].cont_hist_key = None;
        // ss->statScore = 0
        self.state.stack[0].stat_score = 0;
        // (ss+2)->cutoffCnt = 0
        self.state.stack[2].cutoff_cnt = 0;
        self.state.nmp_fail_high_count[1] = 0;
        self.state.critical_ply[0] = 0;
        let (root_unadjusted_static_eval, root_correction_value) =
            self.init_root_static_eval(pos, root_in_check);

        // improving の計算
        // ply=0 では (ss-2)->staticEval = VALUE_NONE(sentinel) なので
        // 初期値 ss->staticEval > (ss-2)->staticEval は常に false。
        // その後 improving |= ss->staticEval >= beta で上書きされる。
        // NMP はルートでは実行されないため（PvNode, cut_node=false）
        // 結果的に improving = ss->staticEval >= beta と等価。
        let root_improving = if root_in_check {
            false
        } else {
            self.state.stack[0].static_eval >= beta
        };

        // ルートでもTTプローブを行う
        let key = transposition_key(pos, &self.search_tune_params);
        let tt = Arc::clone(&self.tt);
        let tt_result = tt.probe(key, pos);
        let tt_hit = tt_result.found;
        let tt_data = tt_result.data;
        // rootNode では ttMove = rootMoves[0]
        let tt_move_root = self.state.root_moves[0].mv();
        let tt_value_root = if tt_hit {
            value_from_tt(tt_data.value, 0)
        } else {
            Value::NONE
        };
        // ttPv: PvNode(常にtrue) || (ttHit && is_pv)
        self.state.stack[0].tt_pv = true;
        self.state.stack[0].tt_hit = tt_hit;
        // ttCapture (root LMRで使用)
        let tt_capture_root = tt_move_root.is_some() && pos.capture_stage(tt_move_root);

        // Step 11. ProbCut
        // root でも ProbCut は実行される。search_node と同じ条件・処理を行う。
        let root_static_eval = self.state.stack[0].static_eval;
        let tt_ctx_root = TTContext {
            key,
            writer: tt_result.writer(),
            depth: tt_data.depth,
            bound: tt_data.bound,
            eval: tt_data.eval,
            hit: tt_hit,
            mv: tt_move_root,
            value: tt_value_root,
            capture: tt_capture_root,
        };
        {
            let ctx = SearchContext {
                tt: &self.tt,
                eval_hash: &self.eval_hash,
                history: &self.history,
                shared: &self.shared_histories,
                cont_history_sentinel: self.cont_history_sentinel,
                generate_all_legal_moves: self.generate_all_legal_moves,
                max_moves_to_draw: self.max_moves_to_draw,
                thread_id: self.thread_id,
                allow_tt_write: self.allow_tt_write,
                tune_params: &self.search_tune_params,
                reductions: &self.reductions,
                draw_value_table: self.draw_value_table,
                entering_king_rule: self.entering_king_rule,
            };
            self.state.set_lmr_laterality(0, 0);
            self.state.set_child_critical_ply(0, true);
            if let Some(v) = try_probcut(
                &mut self.state,
                &ctx,
                pos,
                depth,
                beta,
                root_improving,
                &tt_ctx_root,
                0, // ply
                root_static_eval,
                root_unadjusted_static_eval,
                root_in_check,
                false,      // cut_node (root is never cut_node)
                Move::NONE, // excluded_move
                limits,
                time_manager,
                Self::search_node::<{ NodeType::NonPV as u8 }>,
            ) {
                return v;
            }
        }

        // Step 12. A small Probcut idea
        {
            let small_probcut_beta =
                beta + Value::new(self.search_tune_params.small_probcut_beta_margin);
            if !self.state.seek_mate
                && tt_data.bound.is_lower_or_exact()
                && tt_data.depth >= depth - 4
                && tt_value_root != Value::NONE
                && tt_value_root >= small_probcut_beta
                && !beta.is_mate_score()
                && !tt_value_root.is_mate_score()
            {
                return small_probcut_beta;
            }
        }

        // PVをクリアして前回探索の残留を防ぐ
        self.state.pv_table.clear(0);
        self.state.pv_table.clear(1);

        // quietsSearched, capturesSearched のトラッキング
        let mut quiets_tried = SearchedMoveList::new();
        let mut captures_tried = SearchedMoveList::new();
        // MovePicker でムーブ反復順序を決定
        // ply=0 では全 continuation history が sentinel
        let cont_tables = [ContHistKey::null_sentinel(); 6];
        let mut mp = MovePicker::new(
            pos,
            tt_move_root,
            depth,
            0,
            cont_tables,
            self.generate_all_legal_moves || self.state.root_moves.has_supplemental_moves(),
        );
        mp.set_king_relative_history_weight(self.search_tune_params.king_relative_history_weight);

        let mut best_move = Move::NONE;
        let mut move_count = 0i32;
        loop {
            let mv = {
                let h = unsafe { self.history.as_ref_unchecked() };
                mp.next_move(pos, h, &self.shared_histories)
            };
            if mv == Move::NONE {
                break;
            }
            // MovePicker::next_move の契約により、返された手は現局面で pseudo-legal である。
            debug_assert!(
                pos.pseudo_legal(mv),
                "MovePicker yielded non-pseudo-legal move {}",
                mv.to_usi()
            );
            if !pos.is_legal(mv) {
                continue;
            }

            // rootMoves に含まれる手のみ処理
            let rm_idx = match self.state.root_moves.find_from(mv, 0) {
                Some(idx) => idx,
                None => continue,
            };

            if self.check_abort(limits, time_manager) {
                return Value::ZERO;
            }

            move_count += 1;
            #[cfg(feature = "search-updates")]
            time_manager.report_currmove(
                self.state.root_depth,
                self.state.nodes,
                mv,
                move_count as usize,
                1,
            );

            let gives_check = pos.gives_check(mv);
            let is_capture = pos.is_capture(mv);

            // 探索
            do_move_and_push(
                &mut self.state,
                pos,
                mv,
                gives_check,
                self.tt.as_ref(),
                self.eval_hash.as_ref(),
            );
            // nodes_before は do_move 後に取得
            // (root move 自身の do_move ノードを effort に含めない)
            let nodes_before = self.state.nodes;
            self.state.stack[0].current_move = mv;
            // ss->moveCount = ++moveCount
            // 子ノード(ply 1)が(ss-1)->moveCountを参照するため設定必須
            self.state.stack[0].move_count = move_count;
            self.state.set_lmr_laterality(0, move_count);

            // PASS は to()/moved_piece_after() が未定義のため、null move と同様に扱う
            if mv.is_pass() {
                self.clear_cont_history_for_null(0);
            } else {
                let cont_hist_piece = mv.moved_piece_after();
                let cont_hist_to = mv.to();
                self.set_cont_history_for_move(
                    0,
                    root_in_check,
                    is_capture,
                    cont_hist_piece,
                    cont_hist_to,
                );
            }

            // PVS + LMR（Step 17-19）
            // search<Root>内でLMRが適用される。rootのPvNode+ttPvでは
            // reductionが大きく負になるため、zero-window検証がnewDepthより深くなる。
            let mut new_depth = depth - 1;
            // rootでも全手で statScore を設定してから子ノードを探索する。
            // (moveCount==1 ではLMR補正には使われないが、子ノード側の統計参照で使われる)
            // statScore
            let root_stat_score = if mv.is_pass() {
                0
            } else if is_capture {
                let captured = pos.captured_piece();
                let captured_pt = captured.piece_type();
                let moved_piece = mv.moved_piece_after();
                // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
                let hist = unsafe { self.history.as_ref_unchecked() }.capture_history.get(
                    moved_piece,
                    mv.to(),
                    captured_pt,
                ) as i32;
                self.search_tune_params.lmr_step16_capture_stat_scale_num * piece_value(captured)
                    / 128
                    + hist
            } else {
                let mover = !pos.side_to_move();
                self.root_quiet_stat_score(mover, mv)
            };
            self.state.stack[0].stat_score = root_stat_score;
            let pass_bonus = if mv.is_pass() {
                get_scaled_pass_move_bonus(pos.game_ply())
            } else {
                0
            };
            // 非ゼロ PASS は mate を除外する加算のため、狭い窓の bound を流用しない。
            let value = if pass_bonus != 0 {
                new_depth = self.root_extend_new_depth(
                    mv,
                    tt_move_root,
                    tt_value_root,
                    tt_data.depth,
                    new_depth,
                );
                self.state.set_child_critical_ply(0, true);
                -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                    pos,
                    new_depth,
                    -Value::INFINITE,
                    Value::INFINITE,
                    1,
                    false,
                    limits,
                    time_manager,
                )
            } else if move_count == 1 {
                new_depth = self.root_extend_new_depth(
                    mv,
                    tt_move_root,
                    tt_value_root,
                    tt_data.depth,
                    new_depth,
                );
                // 第1手: full depth PV search (Step 19)
                self.state.set_child_critical_ply(0, true);
                -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                    pos,
                    new_depth,
                    -beta,
                    -alpha,
                    1,
                    false,
                    limits,
                    time_manager,
                )
            } else if depth >= 2 && move_count >= 2 {
                // depth >= 2 && moveCount > 1
                // 第2手以降(depth>=2時): LMR (Step 17) + PV re-search (Step 19)
                let (d, deeper_base, deeper_mul, shallower_thr) = {
                    let tune = &self.search_tune_params;
                    let delta = (beta.raw() - alpha.raw()).abs().max(1);
                    let root_delta = self.state.root_delta.max(1);
                    // improving を使用
                    let mut r = reduction(
                        &self.reductions,
                        tune,
                        root_improving,
                        depth,
                        move_count,
                        delta,
                        root_delta,
                    );

                    // Step 13: ttPv加算
                    // rootでは常にttPv=true
                    r += tune.lmr_ttpv_add;

                    // Step 16: ttPv調整（rootでは常にttPv=true, PvNode=true, cutNode=false）
                    let tt_value_higher = tt_value_exceeds(tt_value_root, alpha) as i32;
                    let tt_depth_ge = (tt_data.depth >= depth) as i32;
                    r -= tune.lmr_step16_ttpv_sub_base
                        + tune.lmr_step16_ttpv_sub_pv_node
                        + tt_value_higher * tune.lmr_step16_ttpv_sub_tt_value
                        + tt_depth_ge * tune.lmr_step16_ttpv_sub_tt_depth;

                    // 基本調整
                    r += tune.lmr_step16_base_add;
                    r -= move_count * tune.lmr_step16_move_count_mul;
                    r -= root_correction_value.abs() / tune.lmr_step16_correction_div.max(1);

                    if tt_capture_root {
                        r += tune.lmr_step16_tt_capture_add;
                    }
                    if self.state.stack[1].cutoff_cnt > 2 {
                        r += tune.lmr_step16_cutoff_count_add;
                    }
                    if mv == tt_move_root {
                        r -= tune.lmr_step16_tt_move_penalty;
                    }

                    let stat_score = self.state.stack[0].stat_score;
                    r -= stat_score * tune.lmr_step16_stat_score_scale_num / 8192;
                    if self.state.seek_mate {
                        r = seek_mate_reduction(r, gives_check);
                    }

                    // d計算 (max(1, min(newDepth - r/1024, newDepth + 2)) + PvNode)
                    let d =
                        std::cmp::max(1, std::cmp::min(new_depth - r / 1024, new_depth + 2)) + 1; // +1 for PvNode

                    (
                        d,
                        tune.lmr_research_deeper_base,
                        tune.lmr_research_deeper_depth_mul,
                        tune.lmr_research_shallower_threshold,
                    )
                };

                // Step 17: LMR zero-window search
                self.state.stack[0].reduction = new_depth - d;
                self.state.set_child_critical_ply(0, false);
                let mut value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                    pos,
                    d,
                    -alpha - Value::new(1),
                    -alpha,
                    1,
                    true,
                    limits,
                    time_manager,
                );
                self.state.stack[0].reduction = 0;

                // LMR fail high後の deeper/shallower 調整
                if value > alpha {
                    let deeper_threshold = deeper_base + deeper_mul * new_depth;
                    let do_deeper =
                        d < new_depth && value > (best_value + Value::new(deeper_threshold));
                    let do_shallower = value < best_value + Value::new(shallower_thr);
                    new_depth += do_deeper as i32 - do_shallower as i32;

                    if new_depth > d {
                        self.state.set_child_critical_ply(0, true);
                        value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                            pos,
                            new_depth,
                            -alpha - Value::new(1),
                            -alpha,
                            1,
                            true,
                            limits,
                            time_manager,
                        );
                    }
                }

                // Post LMR continuation history updates
                // ply=0では (ss-i)->currentMove が全て無効のため全イテレーションがスキップされる（no-op）

                // Step 19: PV re-search (value > alpha の場合のみ)
                if value > alpha {
                    new_depth = self.root_extend_new_depth(
                        mv,
                        tt_move_root,
                        tt_value_root,
                        tt_data.depth,
                        new_depth,
                    );
                    self.state.set_child_critical_ply(0, true);
                    value = -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        1,
                        false,
                        limits,
                        time_manager,
                    );
                }

                value
            } else {
                // LMR対象外 (depth < 2) — Step 18
                // rベースの深さ補正を適用してからPVS
                let step18_depth = {
                    let tune = &self.search_tune_params;
                    let delta = (beta.raw() - alpha.raw()).abs().max(1);
                    let root_delta = self.state.root_delta.max(1);
                    let mut r = reduction(
                        &self.reductions,
                        tune,
                        root_improving,
                        depth,
                        move_count,
                        delta,
                        root_delta,
                    );
                    r += tune.lmr_ttpv_add;
                    let tt_value_higher = tt_value_exceeds(tt_value_root, alpha) as i32;
                    let tt_depth_ge = (tt_data.depth >= depth) as i32;
                    r -= tune.lmr_step16_ttpv_sub_base
                        + tune.lmr_step16_ttpv_sub_pv_node
                        + tt_value_higher * tune.lmr_step16_ttpv_sub_tt_value
                        + tt_depth_ge * tune.lmr_step16_ttpv_sub_tt_depth;
                    r += tune.lmr_step16_base_add;
                    r -= move_count * tune.lmr_step16_move_count_mul;
                    r -= root_correction_value.abs() / tune.lmr_step16_correction_div.max(1);
                    if tt_capture_root {
                        r += tune.lmr_step16_tt_capture_add;
                    }
                    if self.state.stack[1].cutoff_cnt > 2 {
                        r += tune.lmr_step16_cutoff_count_add;
                    }
                    if mv == tt_move_root {
                        r -= tune.lmr_step16_tt_move_penalty;
                    }
                    let stat_score = self.state.stack[0].stat_score;
                    r -= stat_score * tune.lmr_step16_stat_score_scale_num / 8192;
                    if self.state.seek_mate {
                        r = seek_mate_reduction(r, gives_check);
                    }
                    if tt_move_root.is_none() {
                        r += tune.full_depth_no_tt_add;
                    }
                    new_depth
                        - (r > tune.full_depth_r_threshold1) as i32
                        - ((r > tune.full_depth_r_threshold2 && new_depth > 2) as i32)
                };
                // PVS: zero-window search → PV re-search
                self.state.set_child_critical_ply(0, move_count == 1);
                let mut value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                    pos,
                    step18_depth,
                    -alpha - Value::new(1),
                    -alpha,
                    1,
                    true,
                    limits,
                    time_manager,
                );
                if value > alpha {
                    self.state.set_child_critical_ply(0, true);
                    value = -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        1,
                        false,
                        limits,
                        time_manager,
                    );
                }
                value
            };

            self.nnue_pop();
            pos.undo_move(mv);

            // この手に費やしたノード数をeffortに積算
            let nodes_delta = self.state.nodes.saturating_sub(nodes_before);
            self.state.root_moves[rm_idx].effort += nodes_delta as f64;

            if self.state.abort {
                return Value::ZERO;
            }
            let value = apply_pass_move_bonus(value, pass_bonus);

            // averageScore/meanSquaredScoreは全rootムーブに対して更新
            {
                let rm = &mut self.state.root_moves[rm_idx];
                rm.accumulate_score_stats(value);
            }

            // Root move score/PV handling
            // moveCount == 1 (第1手) || value > alpha の場合にスコアとPVを更新
            if move_count == 1 || value > alpha {
                let rm = &mut self.state.root_moves[rm_idx];
                rm.score = value;
                rm.score_lower_bound = value >= beta;
                rm.score_upper_bound = value <= alpha;
                rm.sel_depth = self.state.sel_depth;
                // PVを更新（第1手はfail lowでも常に更新）
                rm.pv.truncate(1);
                rm.pv.extend_from_slice(self.state.pv_table.line(1));
                // 2番目以降の手がalphaを更新した場合にカウント
                if move_count > 1 {
                    self.state.best_move_changes += 1.0;
                }
            } else {
                // PV以外のすべての手は最低値に設定
                self.state.root_moves[rm_idx].score = Value::new(-Value::INFINITE.raw());
            }

            // bestValue/alpha更新
            // Lazy SMP多様化のため、同点の手を確率的に昇格させる
            let inc = Value::new(
                if value == best_value
                    && 2 >= self.state.root_depth // ply(=0) + 2 >= root_depth
                    && (self.state.nodes as i32 & 14) == 0
                    && !Value::new(value.raw().abs() + 1).is_win()
                {
                    1
                } else {
                    0
                },
            );

            if value + inc > best_value {
                best_value = value;

                if value + inc > alpha {
                    best_move = mv;

                    if value >= beta {
                        break;
                    }

                    // alpha改善後、以降の手の探索深さを削減する
                    if depth > 2 && depth < 14 && !value.is_mate_score() {
                        depth -= 2;
                    }

                    // alpha更新はbeta判定・depth減算の後
                    alpha = value;
                }
            }

            // 非best手のトラッキング
            // bestMoveはループ中に更新されるため、alpha更新した手は除外される
            // moveCount <= SEARCHEDLIST_CAPACITY(32) の制限
            if mv != best_move && !mv.is_pass() && move_count <= SEARCHED_MOVES_CAPACITY as i32 {
                if is_capture {
                    captures_tried.push(mv);
                } else {
                    quiets_tried.push(mv);
                }
            }
        }

        let root_move_count = move_count;

        // fail highの場合に最良値を調整する
        if best_value >= beta && !best_value.is_mate_score() && !alpha.is_mate_score() {
            best_value = Value::new((best_value.raw() * depth + beta.raw()) / (depth + 1).max(1));
        }

        // =================================================================
        // History更新（update_all_stats, ）
        // =================================================================
        // alphaを超えるbestMoveが存在する場合のみhistoryを更新する
        // fail-low（bestMove == NONE）の場合はスキップ
        // 注: ply=0のためcontinuation historyの更新はスキップされる（ply < ply_back）
        // 注: prevSq == SQ_NONEのためfail-low countermove bonus/early refutation penaltyもスキップ
        {
            let best_move_for_stats = best_move;
            if best_move_for_stats.is_some() && !best_move_for_stats.is_pass() {
                let is_best_capture = pos.capture_stage(best_move_for_stats);
                let is_tt_move = best_move_for_stats == tt_move_root;
                let tune = self.search_tune_params;
                let history_depth = depth
                    + tune.hist_surprise_depth_add
                        * (!root_in_check && self.state.stack[0].static_eval <= best_value) as i32;
                let bonus = stat_bonus(history_depth, is_tt_move, &tune);
                let malus = stat_malus(history_depth, root_move_count, &tune);
                let us = pos.side_to_move();
                let pawn_key_idx = self.shared_histories.pawn_history_index(pos.pawn_key());

                let best_moved_pc = pos.moved_piece(best_move_for_stats);
                let best_cont_pc = if best_move_for_stats.is_promotion() {
                    best_moved_pc.promote().unwrap_or(best_moved_pc)
                } else {
                    best_moved_pc
                };
                let best_to = best_move_for_stats.to();

                if !is_best_capture {
                    // Quiet best: update_quiet_histories
                    let scaled_bonus = bonus * tune.update_all_stats_quiet_bonus_scale_num / 1024;
                    let scaled_malus = malus * tune.update_all_stats_quiet_malus_scale_num / 1024;

                    {
                        // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                        let h = unsafe { self.history.as_mut_unchecked() };
                        // MainHistory
                        h.main_history.update(us, best_move_for_stats, scaled_bonus);
                        update_king_relative_history(
                            h,
                            &tune,
                            pos,
                            best_cont_pc,
                            best_to,
                            scaled_bonus,
                        );

                        // LowPlyHistory (ply=0 < LOW_PLY_HISTORY_SIZE)
                        let low_ply_bonus = low_ply_history_bonus(scaled_bonus, &tune);
                        h.low_ply_history.update(0, best_move_for_stats, low_ply_bonus);

                        // ContinuationHistory: ply=0では全てスキップ（ply >= ply_back が成立しない）

                        // PawnHistory
                        let pawn_bonus = pawn_history_bonus(scaled_bonus, &tune);
                        self.shared_histories.update_pawn_history(
                            pawn_key_idx,
                            best_cont_pc,
                            best_to,
                            pawn_bonus,
                        );

                        // quiets_triedはbestMove追加段階で除外済みのため
                        // ペナルティループでの重複チェックは不要
                        // (適用手ごとに decay_num/1024 で幾何減衰、非rootの経路と同一)
                        let mut actual_malus = scaled_malus;
                        for &m in quiets_tried.iter() {
                            actual_malus =
                                actual_malus * tune.update_all_stats_quiet_malus_decay_num / 1024;
                            h.main_history.update(us, m, -actual_malus);

                            let low_ply_malus = low_ply_history_bonus(-actual_malus, &tune);
                            h.low_ply_history.update(0, m, low_ply_malus);

                            // ContinuationHistory: ply=0ではスキップ

                            let moved_pc = pos.moved_piece(m);
                            let cont_pc = if m.is_promotion() {
                                moved_pc.promote().unwrap_or(moved_pc)
                            } else {
                                moved_pc
                            };
                            let to = m.to();
                            update_king_relative_history(h, &tune, pos, cont_pc, to, -actual_malus);

                            let pawn_malus = pawn_history_bonus(-actual_malus, &tune);
                            self.shared_histories.update_pawn_history(
                                pawn_key_idx,
                                cont_pc,
                                to,
                                pawn_malus,
                            );
                        }
                    }
                } else {
                    // Capture best: captureHistory更新
                    let captured_pt = pos.piece_on(best_to).piece_type();
                    {
                        // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                        let h = unsafe { self.history.as_mut_unchecked() };
                        h.capture_history.update(
                            best_cont_pc,
                            best_to,
                            captured_pt,
                            bonus * tune.update_all_stats_capture_bonus_scale_num / 1024,
                        );
                    }
                }

                // captures_triedはbestMove追加段階で除外済みのため
                // ペナルティループでの重複チェックは不要
                if !captures_tried.is_empty() {
                    {
                        // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                        let h = unsafe { self.history.as_mut_unchecked() };
                        for &m in captures_tried.iter() {
                            let moved_pc = pos.moved_piece(m);
                            let cont_pc = if m.is_promotion() {
                                moved_pc.promote().unwrap_or(moved_pc)
                            } else {
                                moved_pc
                            };
                            let to = m.to();
                            let captured_pt = pos.piece_on(to).piece_type();
                            h.capture_history.update(
                                cont_pc,
                                to,
                                captured_pt,
                                -malus * tune.update_all_stats_capture_malus_scale_num / 1024,
                            );
                        }
                    }
                }
            }
        }

        // ルートでもTTに保存する
        // rootNode && !pvIdx (single-PV) かつ excludedMove なし → 常に save
        // NOTE: ソートはiterative deepening loop側（engine.rs の stable_sort_range）で実行する
        // TT/CorrectionHistory: bestMoveはalphaを超えた手のみ（fail-low時はNONE）
        // bestMove == MOVE_NONE のとき TT bound は UPPER
        if self.allow_tt_write {
            let bound = if best_value >= beta {
                Bound::Lower
            } else if best_move.is_some() {
                Bound::Exact
            } else {
                Bound::Upper
            };
            let stored_depth = if root_move_count != 0 {
                depth
            } else {
                (depth + 6).min(MAX_PLY - 1)
            };
            // root 保存は統計・トレースを伴わないため、格納可否を見ない。
            let _ = tt_ctx_root.writer.write(
                key,
                value_to_tt(best_value, 0),
                true, // PvNode
                bound,
                stored_depth,
                best_move,
                root_unadjusted_static_eval,
                self.tt.generation(),
            );
            save_move_order_hint(&self.tt, pos, &self.search_tune_params, best_move);
        }

        // rootでもCorrectionHistoryを更新する
        {
            let cond_check = !(root_in_check || best_move.is_some() && pos.is_capture(best_move));
            let cond_eval = (best_value > self.state.stack[0].static_eval) == best_move.is_some();
            let do_update = cond_check && cond_eval;
            if do_update {
                let static_eval = self.state.stack[0].static_eval;
                let divisor = if best_move.is_some() { 10 } else { 8 };
                let bonus = ((best_value.raw() - static_eval.raw()) * depth / divisor)
                    .clamp(-CORRECTION_HISTORY_LIMIT / 4, CORRECTION_HISTORY_LIMIT / 4);
                let ctx = SearchContext {
                    tt: &self.tt,
                    eval_hash: &self.eval_hash,
                    history: &self.history,
                    shared: &self.shared_histories,
                    cont_history_sentinel: self.cont_history_sentinel,
                    generate_all_legal_moves: self.generate_all_legal_moves,
                    max_moves_to_draw: self.max_moves_to_draw,
                    thread_id: self.thread_id,
                    allow_tt_write: self.allow_tt_write,
                    tune_params: &self.search_tune_params,
                    reductions: &self.reductions,
                    draw_value_table: self.draw_value_table,
                    entering_king_rule: self.entering_king_rule,
                };
                update_correction_history(&self.state, &ctx, pos, 0, bonus);
            }
        }

        best_value
    }

    /// 特定のPVライン（pv_idx）のみを探索
    ///
    /// pv_idx以降の手のみを探索対象とし、0..pv_idxの手は固定とみなす。
    ///
    /// # Arguments
    /// * `pos` - 現在の局面
    /// * `depth` - 探索深さ
    /// * `alpha` - アルファ値
    /// * `beta` - ベータ値
    /// * `pv_idx` - 探索対象のPVインデックス（0-indexed）
    /// * `limits` - 探索制限
    /// * `time_manager` - 時間管理
    pub(crate) fn search_root_for_pv(
        &mut self,
        pos: &mut Position,
        depth: Depth,
        alpha: Value,
        beta: Value,
        pv_idx: usize,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
    ) -> Value {
        #[cfg(feature = "allocation-stats")]
        let _allocation_scope =
            crate::allocation_stats::Scope::enter(crate::allocation_stats::Phase::Tree);
        // rootNode && pvIdx の経路のみこの関数が担当する。
        // pv_idx == 0 は search_root() を使い、root TT save はそちらでのみ実行する。
        debug_assert!(pv_idx > 0);
        if let Some(liveness) = self.state.depth_liveness.as_mut() {
            liveness.search_entry_depth[0] = depth;
            liveness.nondecreasing_depth_run[0] = 0;
        }

        // 千日手評価値テーブルの初期化
        self.init_draw_value_table(pos.side_to_move());

        self.state.root_delta = (beta.raw() - alpha.raw()).abs().max(1);

        let mut alpha = alpha;
        let mut best_value = Value::new(-32001);
        let mut best_rm_idx = pv_idx;
        let root_in_check = pos.in_check();

        self.state.stack[0].in_check = root_in_check;
        self.state.set_previous_pv_from_root(pv_idx);
        self.state.set_root_follow_pv();
        self.state.stack[0].cont_history_ptr = self.cont_history_sentinel;
        self.state.stack[0].cont_correction_ptr = self.cont_correction_sentinel;
        self.state.stack[0].cont_hist_key = None;
        // root探索開始時の初期化
        self.state.stack[0].stat_score = 0;
        self.state.stack[2].cutoff_cnt = 0;
        self.state.nmp_fail_high_count[1] = 0;
        self.state.critical_ply[0] = 0;
        let (_root_unadjusted_static_eval, root_correction_value) =
            self.init_root_static_eval(pos, root_in_check);

        // improving の計算
        let root_improving = if root_in_check {
            false
        } else {
            self.state.stack[0].static_eval >= beta
        };

        // rootでもTT probeを行い、ttHit/ttPvを更新
        let key = transposition_key(pos, &self.search_tune_params);
        let tt = Arc::clone(&self.tt);
        let tt_result = tt.probe(key, pos);
        let tt_hit = tt_result.found;
        let tt_data = tt_result.data;
        // rootNode && pvIdx 経路では rootMoves[pv_idx] を ttMove 相当として扱う。
        let tt_move_root = self.state.root_moves[pv_idx].mv();
        let tt_value_root = if tt_hit {
            value_from_tt(tt_data.value, 0)
        } else {
            Value::NONE
        };
        let tt_capture_root = tt_move_root.is_some() && pos.capture_stage(tt_move_root);
        self.state.stack[0].tt_hit = tt_hit;
        self.state.stack[0].tt_pv = true;

        // PVをクリアして前回探索の残留を防ぐ
        self.state.pv_table.clear(0);
        self.state.pv_table.clear(1);

        // pv_idx以降の手のみを探索
        for rm_idx in pv_idx..self.state.root_moves.len() {
            if self.check_abort(limits, time_manager) {
                return Value::ZERO;
            }

            let mv = self.state.root_moves[rm_idx].mv();
            #[cfg(feature = "search-updates")]
            time_manager.report_currmove(
                self.state.root_depth,
                self.state.nodes,
                mv,
                rm_idx + 1,
                pv_idx + 1,
            );
            let gives_check = pos.gives_check(mv);
            let is_capture = pos.is_capture(mv);

            // 探索
            do_move_and_push(
                &mut self.state,
                pos,
                mv,
                gives_check,
                self.tt.as_ref(),
                self.eval_hash.as_ref(),
            );
            // nodes_before は do_move 後に取得
            // (root move 自身の do_move ノードを effort に含めない)
            let nodes_before = self.state.nodes;
            self.state.stack[0].current_move = mv;
            // ss->moveCount = ++moveCount
            self.state.stack[0].move_count = (rm_idx + 1) as i32;
            // MultiPV では各行の先頭の手 (rm_idx == pv_idx) を 1 手目として数える。
            self.state.set_lmr_laterality(0, (rm_idx - pv_idx + 1) as i32);

            // PASS は to()/moved_piece_after() が未定義のため、null move と同様に扱う
            if mv.is_pass() {
                self.clear_cont_history_for_null(0);
            } else {
                let cont_hist_piece = mv.moved_piece_after();
                let cont_hist_to = mv.to();
                self.set_cont_history_for_move(
                    0,
                    root_in_check,
                    is_capture,
                    cont_hist_piece,
                    cont_hist_to,
                );
            }

            // statScore
            // do_move 後に計算する（captured_piece() / side_to_move() は do_move 後の状態を参照）
            self.state.stack[0].stat_score = if mv.is_pass() {
                0
            } else if is_capture {
                let captured = pos.captured_piece();
                let captured_pt = captured.piece_type();
                let moved_piece = mv.moved_piece_after();
                // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
                let hist = unsafe { self.history.as_ref_unchecked() }.capture_history.get(
                    moved_piece,
                    mv.to(),
                    captured_pt,
                ) as i32;
                self.search_tune_params.lmr_step16_capture_stat_scale_num * piece_value(captured)
                    / 128
                    + hist
            } else {
                let mover = !pos.side_to_move();
                self.root_quiet_stat_score(mover, mv)
            };

            let mut new_depth = depth - 1;

            // PVS: 最初の手（このPVラインの候補）はPV探索
            let pass_bonus = if mv.is_pass() {
                get_scaled_pass_move_bonus(pos.game_ply())
            } else {
                0
            };
            // 非ゼロ PASS は mate を除外する加算のため、狭い窓の bound を流用しない。
            let value = if pass_bonus != 0 {
                new_depth = self.root_extend_new_depth(
                    mv,
                    tt_move_root,
                    tt_value_root,
                    tt_data.depth,
                    new_depth,
                );
                self.state.set_child_critical_ply(0, true);
                -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                    pos,
                    new_depth,
                    -Value::INFINITE,
                    Value::INFINITE,
                    1,
                    false,
                    limits,
                    time_manager,
                )
            } else if rm_idx == pv_idx {
                new_depth = self.root_extend_new_depth(
                    mv,
                    tt_move_root,
                    tt_value_root,
                    tt_data.depth,
                    new_depth,
                );
                self.state.set_child_critical_ply(0, true);
                -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                    pos,
                    new_depth,
                    -beta,
                    -alpha,
                    1,
                    false,
                    limits,
                    time_manager,
                )
            } else if depth >= 2 {
                // Step 17: LMR (depth >= 2 && moveCount > 1)
                let (d, deeper_base, deeper_mul, shallower_thr) = {
                    let tune = &self.search_tune_params;
                    let delta = (beta.raw() - alpha.raw()).abs().max(1);
                    let root_delta = self.state.root_delta.max(1);
                    // improving を使用
                    let mut r = reduction(
                        &self.reductions,
                        tune,
                        root_improving,
                        depth,
                        (rm_idx + 1) as i32,
                        delta,
                        root_delta,
                    );

                    // Step 13: ttPv加算
                    r += tune.lmr_ttpv_add;

                    // Step 16: ttPv調整（rootでは常にttPv=true, PvNode=true, cutNode=false）
                    let tt_value_higher = tt_value_exceeds(tt_value_root, alpha) as i32;
                    let tt_depth_ge = (tt_data.depth >= depth) as i32;
                    r -= tune.lmr_step16_ttpv_sub_base
                        + tune.lmr_step16_ttpv_sub_pv_node
                        + tt_value_higher * tune.lmr_step16_ttpv_sub_tt_value
                        + tt_depth_ge * tune.lmr_step16_ttpv_sub_tt_depth;

                    // 基本調整
                    r += tune.lmr_step16_base_add;
                    r -= (rm_idx + 1) as i32 * tune.lmr_step16_move_count_mul;
                    r -= root_correction_value.abs() / tune.lmr_step16_correction_div.max(1);

                    if tt_capture_root {
                        r += tune.lmr_step16_tt_capture_add;
                    }
                    if self.state.stack[1].cutoff_cnt > 2 {
                        r += tune.lmr_step16_cutoff_count_add;
                    }
                    if mv == tt_move_root {
                        r -= tune.lmr_step16_tt_move_penalty;
                    }

                    let stat_score = self.state.stack[0].stat_score;
                    r -= stat_score * tune.lmr_step16_stat_score_scale_num / 8192;
                    if self.state.seek_mate {
                        r = seek_mate_reduction(r, gives_check);
                    }

                    // d計算 (max(1, min(newDepth - r/1024, newDepth + 2)) + PvNode)
                    let d =
                        std::cmp::max(1, std::cmp::min(new_depth - r / 1024, new_depth + 2)) + 1; // +1 for PvNode
                    (
                        d,
                        tune.lmr_research_deeper_base,
                        tune.lmr_research_deeper_depth_mul,
                        tune.lmr_research_shallower_threshold,
                    )
                };

                // Step 17: LMR zero-window search
                self.state.stack[0].reduction = new_depth - d;
                self.state.set_child_critical_ply(0, false);
                let mut value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                    pos,
                    d,
                    -alpha - Value::new(1),
                    -alpha,
                    1,
                    true,
                    limits,
                    time_manager,
                );
                self.state.stack[0].reduction = 0;

                // LMR fail high後の deeper/shallower 調整
                if value > alpha {
                    let deeper_threshold = deeper_base + deeper_mul * new_depth;
                    let do_deeper =
                        d < new_depth && value > (best_value + Value::new(deeper_threshold));
                    let do_shallower = value < best_value + Value::new(shallower_thr);
                    new_depth += do_deeper as i32 - do_shallower as i32;

                    if new_depth > d {
                        self.state.set_child_critical_ply(0, true);
                        value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                            pos,
                            new_depth,
                            -alpha - Value::new(1),
                            -alpha,
                            1,
                            true,
                            limits,
                            time_manager,
                        );
                    }
                }

                // PvNodeでalphaを超えたら再探索（value<beta条件は付けない）
                if value > alpha {
                    new_depth = self.root_extend_new_depth(
                        mv,
                        tt_move_root,
                        tt_value_root,
                        tt_data.depth,
                        new_depth,
                    );
                    self.state.set_child_critical_ply(0, true);
                    value = -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        1,
                        false,
                        limits,
                        time_manager,
                    );
                }

                value
            } else {
                // Step 18: LMR 対象外 (depth < 2)
                let tune = &self.search_tune_params;
                let delta = (beta.raw() - alpha.raw()).abs().max(1);
                let root_delta = self.state.root_delta.max(1);
                let mut r = reduction(
                    &self.reductions,
                    tune,
                    root_improving,
                    depth,
                    (rm_idx + 1) as i32,
                    delta,
                    root_delta,
                );
                r += tune.lmr_ttpv_add;
                let tt_value_higher = tt_value_exceeds(tt_value_root, alpha) as i32;
                let tt_depth_ge = (tt_data.depth >= depth) as i32;
                r -= tune.lmr_step16_ttpv_sub_base
                    + tune.lmr_step16_ttpv_sub_pv_node
                    + tt_value_higher * tune.lmr_step16_ttpv_sub_tt_value
                    + tt_depth_ge * tune.lmr_step16_ttpv_sub_tt_depth;
                r += tune.lmr_step16_base_add;
                r -= (rm_idx + 1) as i32 * tune.lmr_step16_move_count_mul;
                r -= root_correction_value.abs() / tune.lmr_step16_correction_div.max(1);
                if tt_capture_root {
                    r += tune.lmr_step16_tt_capture_add;
                }
                if self.state.stack[1].cutoff_cnt > 2 {
                    r += tune.lmr_step16_cutoff_count_add;
                }
                if mv == tt_move_root {
                    r -= tune.lmr_step16_tt_move_penalty;
                }
                let stat_score = self.state.stack[0].stat_score;
                r -= stat_score * tune.lmr_step16_stat_score_scale_num / 8192;
                if self.state.seek_mate {
                    r = seek_mate_reduction(r, gives_check);
                }
                if tt_move_root.is_none() {
                    r += tune.full_depth_no_tt_add;
                }
                let step18_depth = new_depth
                    - (r > tune.full_depth_r_threshold1) as i32
                    - ((r > tune.full_depth_r_threshold2 && new_depth > 2) as i32);
                self.state.set_child_critical_ply(0, rm_idx == pv_idx);
                let mut value = -self.search_node_wrapper::<{ NodeType::NonPV as u8 }>(
                    pos,
                    step18_depth,
                    -alpha - Value::new(1),
                    -alpha,
                    1,
                    true,
                    limits,
                    time_manager,
                );
                if value > alpha {
                    self.state.set_child_critical_ply(0, true);
                    value = -self.search_node_wrapper::<{ NodeType::PV as u8 }>(
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        1,
                        false,
                        limits,
                        time_manager,
                    );
                }
                value
            };

            self.nnue_pop();
            pos.undo_move(mv);

            // この手に費やしたノード数をeffortに積算
            let nodes_delta = self.state.nodes.saturating_sub(nodes_before);
            self.state.root_moves[rm_idx].effort += nodes_delta as f64;

            if self.state.abort {
                return Value::ZERO;
            }
            let value = apply_pass_move_bonus(value, pass_bonus);

            // スコア更新
            let mut updated_alpha = rm_idx == pv_idx; // PVラインの先頭は維持
            {
                let rm = &mut self.state.root_moves[rm_idx];
                rm.score = value;
                rm.score_lower_bound = value >= beta;
                rm.score_upper_bound = value <= alpha;
                rm.sel_depth = self.state.sel_depth;
                rm.accumulate_score_stats(value);
            }

            if value > best_value {
                best_value = value;

                if value > alpha {
                    // best_move_changesのカウント（2番目以降の手で更新された場合）
                    // MultiPVでは pv_idx == 0（第1PVライン）のみカウントする
                    if pv_idx == 0 && rm_idx > pv_idx {
                        self.state.best_move_changes += 1.0;
                    }

                    best_rm_idx = rm_idx;
                    updated_alpha = true;

                    // PVを更新
                    self.state.root_moves[rm_idx].pv.truncate(1);
                    self.state.root_moves[rm_idx].pv.extend_from_slice(self.state.pv_table.line(1));

                    if value >= beta {
                        break;
                    }

                    // alpha更新はbeta判定の後
                    alpha = value;
                }
            }

            // α未更新の手は -INFINITE で前回順序を保持
            if !updated_alpha {
                self.state.root_moves[rm_idx].score = Value::new(-Value::INFINITE.raw());
            }
        }

        // 最善手をpv_idxの位置に移動
        self.state.root_moves.move_to_index(best_rm_idx, pv_idx);

        // rootNode && pvIdx では TT 保存しない。
        // save条件は search<Root>() 側の `!excludedMove && !(rootNode && pvIdx)` と等価。
        best_value
    }

    /// 通常探索ノード（ラッパー）
    ///
    /// search_node 関連関数へのエイリアス。既存の呼び出し元との互換性のため維持。
    #[inline]
    pub(super) fn search_node_wrapper<const NT: u8>(
        &mut self,
        pos: &mut Position,
        depth: Depth,
        alpha: Value,
        beta: Value,
        ply: i32,
        cut_node: bool,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
    ) -> Value {
        if ply >= 1 {
            let parent_ply = ply - 1;
            let parent_move = self.state.stack[parent_ply as usize].current_move;
            self.state.set_child_follow_pv(parent_ply, parent_move);
        }
        // SearchContext を直接構築して借用の競合を避ける
        let ctx = SearchContext {
            tt: &self.tt,
            eval_hash: &self.eval_hash,
            history: &self.history,
            shared: &self.shared_histories,
            cont_history_sentinel: self.cont_history_sentinel,
            generate_all_legal_moves: self.generate_all_legal_moves,
            max_moves_to_draw: self.max_moves_to_draw,
            thread_id: self.thread_id,
            allow_tt_write: self.allow_tt_write,
            tune_params: &self.search_tune_params,
            reductions: &self.reductions,
            draw_value_table: self.draw_value_table,
            entering_king_rule: self.entering_king_rule,
        };
        Self::search_node::<NT>(
            &mut self.state,
            &ctx,
            pos,
            depth,
            alpha,
            beta,
            ply,
            cut_node,
            limits,
            time_manager,
        )
    }

    /// 通常探索ノード（関連関数版）
    ///
    /// NTは NodeType を const genericで受け取る（コンパイル時最適化）
    /// cut_node は「βカットが期待される（ゼロウィンドウの非PVなど）」ときに true を渡す。
    /// 再探索やPV探索では all_node 扱いにするため false を渡す。
    pub(super) fn search_node<const NT: u8>(
        st: &mut SearchState,
        ctx: &SearchContext<'_>,
        pos: &mut Position,
        depth: Depth,
        alpha: Value,
        beta: Value,
        ply: i32,
        cut_node: bool,
        limits: &LimitsType,
        time_manager: &mut TimeManagement,
    ) -> Value {
        inc_stat!(st, nodes_searched);
        inc_stat_by_depth!(st, nodes_by_depth, depth);
        let pv_node = NT == NodeType::PV as u8 || NT == NodeType::Root as u8;
        let mut depth = depth;
        let in_check = pos.in_check();
        // allNode: !(PvNode || cutNode)
        let all_node = !(pv_node || cut_node);
        let mut alpha = alpha;
        let mut beta = beta;

        // 深さが0以下なら静止探索へ
        if depth <= DEPTH_QS {
            return qsearch::<NT>(st, ctx, pos, alpha, beta, ply, limits, time_manager);
        }

        // 最大深さチェック
        if ply >= MAX_PLY {
            return if in_check {
                Value::ZERO
            } else {
                let raw = nnue_evaluate(st, pos);
                apply_quiet_decay(pos, raw, ctx.tune_params)
            };
        }

        // 親の PvTable::update はこの ply の行をそのままコピーする。千日手・中断・
        // Mate Distance Pruning 等の早期 return でも兄弟ノードの行を渡さないよう、
        // それらより前に空にする。
        if pv_node {
            st.pv_table.clear(ply as usize);
            st.pv_table.clear((ply + 1) as usize);
        }

        let liveness_nodes = st.nodes;
        if let Some(liveness) = st.depth_liveness.as_mut() {
            let excluded_search = st.stack[ply as usize].excluded_move.is_some();
            depth = liveness.update_depth(
                liveness_nodes,
                depth,
                ply,
                excluded_search,
                ctx.tune_params.depth_liveness_node_threshold,
                ctx.tune_params.depth_liveness_run_threshold,
            );
            if depth <= DEPTH_QS {
                return qsearch::<NT>(st, ctx, pos, alpha, beta, ply, limits, time_manager);
            }
        }

        // 選択的深さを更新
        if pv_node && st.sel_depth < ply + 1 {
            st.sel_depth = ply + 1;
        }

        // 中断チェック
        if check_abort(st, ctx, limits, time_manager) {
            return Value::ZERO;
        }

        // =====================================================================
        // Step 2. Check for repetition (千日手チェック)
        // =====================================================================
        // TTプローブの前に千日手を判定する
        if NT != NodeType::Root as u8 {
            let rep_state = pos.repetition_state(ply);
            if rep_state.is_repetition() || rep_state.is_superior_inferior() {
                let v = draw_value(rep_state, pos.side_to_move(), &ctx.draw_value_table);
                if v != Value::NONE {
                    if rep_state == RepetitionState::Draw {
                        let jittered = Value::new(v.raw() + draw_jitter(st.nodes, ctx.tune_params));
                        return jittered;
                    }
                    return value_from_tt(v, ply);
                }
            }

            // 引き分け手数ルール（MaxMovesToDrawオプション）
            // draw_value(REPETITION_DRAW, stm) + value_draw(nodes)
            if ctx.max_moves_to_draw > 0 && pos.game_ply() > ctx.max_moves_to_draw {
                return Value::new(
                    ctx.draw_value_table[pos.side_to_move() as usize].raw()
                        + draw_jitter(st.nodes, ctx.tune_params),
                );
            }
        }

        // =====================================================================
        // Step 3. Mate Distance Pruning
        // =====================================================================
        // 詰みまでの手数による枝刈り。
        // - 現在のplyで詰まされる場合のスコア(mated_in(ply))より低いalphaは意味がない
        // - 次の手で詰ます場合のスコア(mate_in(ply+1))より高いbetaは意味がない
        // - 補正後にalpha >= betaなら即座にカット
        if NT != NodeType::Root as u8 {
            alpha = alpha.max(Value::mated_in(ply));
            beta = beta.min(Value::mate_in(ply + 1));
            if alpha >= beta {
                return alpha;
            }
        }

        // スタック設定
        // SAFETY: ply < MAX_PLY (246) は上のガードで保証。STACK_SIZE = MAX_PLY + 10 = 256。
        //         ply+2 < 248 < STACK_SIZE。
        let ss = unsafe { st.stack.get_unchecked_mut(ply as usize) };
        ss.in_check = in_check;
        ss.move_count = 0;
        ss.stat_score = 0;
        // (ss+2)->cutoffCnt = 0（祖父ノードがリセット）
        // 兄弟ノード間で cutoff_cnt が蓄積されるように ply+2 を初期化する
        unsafe { st.stack.get_unchecked_mut((ply + 2) as usize) }.cutoff_cnt = 0;
        st.nmp_fail_high_count[(ply + 1) as usize] = 0;

        let prior_reduction = take_prior_reduction(st, ply);
        // SAFETY: ply < MAX_PLY < STACK_SIZE。
        unsafe { st.stack.get_unchecked_mut(ply as usize) }.reduction = 0;

        // Singular Extension用の除外手を取得
        let excluded_move = unsafe { st.stack.get_unchecked(ply as usize) }.excluded_move;
        // priorCapture は「1手前が捕獲手か」を局面状態から判定
        let prior_capture = pos.captured_piece().is_some();

        // 置換表プローブ（即時カットオフ含む）
        let tt_ctx = match probe_transposition::<NT>(
            st,
            ctx,
            pos,
            depth,
            beta,
            ply,
            pv_node,
            in_check,
            excluded_move,
            cut_node,
        ) {
            ProbeOutcome::Continue(c) => c,
            ProbeOutcome::Cutoff {
                value,
                tt_move: cutoff_tt_move,
                tt_capture: cutoff_tt_capture,
            } => {
                inc_stat!(st, tt_cutoff);
                inc_stat_by_depth!(st, tt_cutoff_by_depth, depth);

                // TTカットオフ時のヒストリ更新
                if cutoff_tt_move.is_some() && value.raw() >= beta.raw() {
                    // quiet ttMoveがfail-highした場合、quiet_historiesを更新
                    if !cutoff_tt_capture {
                        let bonus = (ctx.tune_params.tt_cutoff_quiet_bonus_depth_mult * depth
                            + ctx.tune_params.tt_cutoff_quiet_bonus_offset)
                            .min(ctx.tune_params.tt_cutoff_quiet_bonus_max);
                        {
                            // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                            let h = unsafe { ctx.history.as_mut_unchecked() };
                            update_quiet_histories(
                                h,
                                ctx.shared,
                                &st.stack,
                                ctx.tune_params,
                                pos,
                                ply,
                                in_check,
                                cutoff_tt_move,
                                bonus,
                            );
                        }
                    }

                    // 1手前の早期quiet手へのペナルティ
                    // prevSq != SQ_NONE && (ss-1)->moveCount <= 4 && !priorCapture
                    if ply >= 1 {
                        let prev_ply = (ply - 1) as usize;
                        let prev_move_count = st.stack[prev_ply].move_count;
                        let prev_move = st.stack[prev_ply].current_move;
                        if prev_move.is_normal() && prev_move_count <= 4 && !prior_capture {
                            let prev_sq = prev_move.to();
                            let prev_piece = pos.piece_on(prev_sq);
                            let prev_in_check = st.stack[prev_ply].in_check;
                            {
                                // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                                let h = unsafe { ctx.history.as_mut_unchecked() };
                                update_continuation_histories(
                                    h,
                                    &st.stack,
                                    ctx.tune_params,
                                    ply - 1,
                                    prev_in_check,
                                    prev_piece,
                                    prev_sq,
                                    ctx.tune_params.tt_cutoff_cont_hist_penalty,
                                );
                            }
                        }
                    }
                }

                return value;
            }
        };
        let tt_move = tt_ctx.mv;
        let tt_value = tt_ctx.value;
        let tt_hit = tt_ctx.hit;
        let tt_depth = tt_ctx.depth;
        let tt_bound = tt_ctx.bound;
        let _tt_capture = tt_ctx.capture;

        // 静的評価
        let eval_ctx =
            compute_eval_context(st, ctx, pos, ply, in_check, pv_node, &tt_ctx, excluded_move);
        let mut improving = eval_ctx.improving();
        let opponent_worsening = eval_ctx.opponent_worsening();

        // evalDiff によるヒストリ更新
        // in_check時はこのブロック自体がスキップされる
        // 条件: !in_check && (ss-1)->currentMove が有効 && !(ss-1)->inCheck && !priorCapture
        if !in_check && ply >= 1 {
            let prev_ply = (ply - 1) as usize;
            let prev_move = st.stack[prev_ply].current_move;
            let prev_in_check = st.stack[prev_ply].in_check;

            if prev_move.is_normal() && !prev_in_check && !prior_capture {
                // -(prev + curr): 相手の手で自分の評価が良くなったかを測定
                let tune = ctx.tune_params;
                let eval_diff =
                    (-static_eval_sum(eval_ctx.static_eval, st.stack[prev_ply].static_eval))
                        .clamp(tune.eval_diff_clamp_min, tune.eval_diff_clamp_max)
                        + tune.eval_diff_offset;
                let opponent = !pos.side_to_move();
                let prev_sq = prev_move.to();

                {
                    // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                    let h = unsafe { ctx.history.as_mut_unchecked() };
                    // mainHistory 更新
                    h.main_history.update(
                        opponent,
                        prev_move,
                        eval_diff * tune.eval_diff_main_hist_mult,
                    );

                    // pawnHistory 更新
                    // 条件:
                    // - !ttHit: TTヒット時はスキップ（既に十分な情報がある）
                    // - piece != Pawn: 「pawnHistory」は歩の配置に対する駒の評価履歴
                    //   （歩自体の手は対象外、駒を動かしたときの評価）
                    // - !promotion: 成り手は駒種が変わるため対象外
                    if !tt_hit {
                        let prev_piece = pos.piece_on(prev_sq);
                        if prev_piece.piece_type() != PieceType::Pawn && !prev_move.is_promotion() {
                            let pawn_idx = ctx.shared.pawn_history_index(pos.pawn_key());
                            ctx.shared.update_pawn_history(
                                pawn_idx,
                                prev_piece,
                                prev_sq,
                                eval_diff * tune.eval_diff_pawn_hist_mult,
                            );
                        }
                    }
                }
            }
        }

        // priorReduction に応じた深さ調整
        // in_check時はMOVES_LOOPにジャンプするため、このブロックは実行されない
        if !in_check {
            if prior_reduction
                >= if depth < ctx.tune_params.iir_depth_boundary {
                    ctx.tune_params.iir_prior_reduction_threshold_shallow
                } else {
                    ctx.tune_params.iir_prior_reduction_threshold_deep
                }
                && !opponent_worsening
            {
                depth += 1;
            }
            if prior_reduction >= 2
                && depth >= 2
                && ply >= 1
                && static_eval_sum(eval_ctx.static_eval, st.stack[(ply - 1) as usize].static_eval)
                    > ctx.tune_params.iir_eval_sum_threshold
            {
                depth -= 1;
            }
        }

        if let Some(v) = try_razoring::<NT>(
            st,
            ctx,
            pos,
            depth,
            alpha,
            beta,
            ply,
            pv_node,
            in_check,
            eval_ctx.eval,
            limits,
            time_manager,
        ) {
            return v;
        }

        // TT の手が駒取りかどうか判定
        let tt_capture = tt_move.is_some() && pos.capture_stage(tt_move);

        if let Some(v) = try_futility_pruning(
            FutilityParams {
                depth,
                beta,
                static_eval: eval_ctx.eval,
                correction_value: eval_ctx.correction_value,
                improving,
                opponent_worsening,
                tt_hit,
                tt_move_exists: tt_move.is_some(),
                tt_capture,
                tt_pv: st.stack[ply as usize].tt_pv,
                in_check,
            },
            ctx.tune_params,
        ) {
            inc_stat!(st, futility_pruned);
            inc_stat_by_depth!(st, futility_by_depth, depth);
            return v;
        }

        let null_move = try_null_move_pruning::<NT, _>(
            st,
            ctx,
            pos,
            depth,
            beta,
            ply,
            cut_node,
            in_check,
            eval_ctx.static_eval,
            improving,
            excluded_move,
            tt_value,
            tt_bound,
            tt_depth,
            limits,
            time_manager,
            Self::search_node::<{ NodeType::NonPV as u8 }>,
        );
        if let Some(v) = null_move.cutoff {
            return v;
        }
        improving = null_move.improving;
        if null_move.reduce_depth {
            depth -= 1;
        }

        // Internal Iterative Reductions（improving再計算後に実施）
        // in_check時はMOVES_LOOPにジャンプするため、このブロックは実行されない
        if !in_check
            && !all_node
            && depth >= 6
            && tt_move.is_none()
            && prior_reduction <= 3
            && !st.stack[ply as usize].follow_pv
        {
            depth -= 1;
        }
        st.set_lmr_laterality(ply, 0);
        st.set_child_critical_ply(ply, true);
        if let Some(v) = try_probcut(
            st,
            ctx,
            pos,
            depth,
            beta,
            improving,
            &tt_ctx,
            ply,
            // NMP verification searchが同一plyでsearch_nodeを呼び
            // stack[ply].static_evalを上書きするため、検証後の値を使う。
            // eval_ctx.static_eval は検証前のスナップショットなので使わない。
            st.stack[ply as usize].static_eval,
            eval_ctx.unadjusted_static_eval,
            in_check,
            cut_node,
            excluded_move,
            limits,
            time_manager,
            Self::search_node::<{ NodeType::NonPV as u8 }>,
        ) {
            return v;
        }

        // =================================================================
        // Step 12. A small Probcut idea（moves_loop直前）
        // =================================================================
        // TTのLower boundが十分深く、probCutBeta以上の値を持つなら即座にカット。
        // in_check時もこのステップは実行される。
        {
            let small_probcut_beta = beta + Value::new(ctx.tune_params.small_probcut_beta_margin);
            if !st.seek_mate
                && tt_bound.is_lower_or_exact()
                && tt_depth >= depth - 4
                && tt_value != Value::NONE
                && tt_value >= small_probcut_beta
                && !beta.is_mate_score()
                && !tt_value.is_mate_score()
            {
                return small_probcut_beta;
            }
        }

        // =================================================================
        // 指し手ループ（lazy generation）
        // =================================================================
        let mut best_value = Value::new(-32001);
        let mut best_move = Move::NONE;
        let mut move_count = 0;
        let mut quiets_tried = SearchedMoveList::new();
        let mut captures_tried = SearchedMoveList::new();
        let mover = pos.side_to_move();
        let pawn_history_index = ctx.shared.pawn_history_index(pos.pawn_key());

        // qsearch/ProbCut互換: 捕獲フェーズではTT手もcapture_stageで制約
        let tt_move = if depth <= DEPTH_QS
            && tt_move.is_some()
            && (!pos.capture_stage(tt_move) && !pos.gives_check(tt_move) || depth < -16)
        {
            Move::NONE
        } else {
            tt_move
        };

        // MovePickerを作成（lazy generation）
        let cont_tables = cont_history_keys(st, ply);
        // contHist[0], contHist[1] の参照元はノード先頭で固定する。
        let cont_hist_ptr_1 = cont_history_ptr(st, ctx, ply, 1);
        let cont_hist_ptr_2 = cont_history_ptr(st, ctx, ply, 2);
        let picker_move = move_order_hint(ctx.tt, pos, ctx.tune_params, tt_move, false);
        let mut mp = MovePicker::new(
            pos,
            picker_move,
            depth,
            ply,
            cont_tables,
            ctx.generate_all_legal_moves,
        );
        mp.set_king_relative_history_weight(ctx.tune_params.king_relative_history_weight);

        // Singular Extension用の変数
        let tt_pv = st.stack[ply as usize].tt_pv;
        let root_node = NT == NodeType::Root as u8;

        // LMPが発火したかどうか
        let mut lmp_triggered = false;

        loop {
            // 次の手を取得（lazy generation）
            // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
            let mv = {
                let h = unsafe { ctx.history.as_ref_unchecked() };
                mp.next_move(pos, h, ctx.shared)
            };
            if mv == Move::NONE {
                break;
            }
            // Singular Extension用の除外手をスキップ
            if mv == excluded_move {
                continue;
            }
            // MovePicker::next_move の契約により、返された手は現局面で pseudo-legal である。
            debug_assert!(
                pos.pseudo_legal(mv),
                "MovePicker yielded non-pseudo-legal move {}",
                mv.to_usi()
            );
            if !pos.is_legal(mv) {
                continue;
            }
            if check_abort(st, ctx, limits, time_manager) {
                return Value::ZERO;
            }

            move_count += 1;
            st.stack[ply as usize].move_count = move_count;
            // NonPV で探索した手が同点昇格等で best_move になったときに、前の兄弟の行を
            // 子の続きとしてコピーしないよう、手ごとに子の行を空にしておく。
            if pv_node {
                st.pv_table.clear((ply + 1) as usize);
            }

            let is_capture = pos.is_capture(mv);
            prefetch_child(pos, mv, ctx.tt, ctx.eval_hash);
            let gives_check = pos.gives_check(mv);

            let mut new_depth = depth - 1;
            let mut extension = 0i32;
            // reduction/LMP/Step14はSE前のdepthを使う（SE後のdepth++の影響を受けない）
            let original_depth = depth;

            // =============================================================
            // Reduction計算（SE前に計算。SE内でtt_pvが上書きされる前の値を使う）
            // =============================================================
            let delta = (beta.raw() - alpha.raw()).max(0);
            let mut r = reduction(
                ctx.reductions,
                ctx.tune_params,
                improving,
                original_depth,
                move_count,
                delta,
                st.root_delta.max(1),
            );

            // ttPv時にreductionを増やす
            // SE前のtt_pvを使う必要がある（SE内のsearch_nodeがtt_pvを上書きする可能性がある）
            if st.stack[ply as usize].tt_pv {
                r += ctx.tune_params.lmr_ttpv_add;
            }

            let lmr_depth = new_depth - r / 1024;

            // =============================================================
            // Step 14. Pruning at shallow depths（SEの前に実行）
            // =============================================================
            // SE内のsearch_nodeがtt_pvやstackを上書きする前にStep14の枝刈り判定を行う。

            // LMP: moveCount >= limitのとき、quiet手の生成をスキップ
            if !root_node && !best_value.is_loss() {
                let depth_sq_term =
                    original_depth * original_depth * ctx.tune_params.lmp_depth_sq_num / 1024;
                let lmp_limit = (ctx.tune_params.lmp_base + depth_sq_term) / (2 - improving as i32);
                if move_count >= lmp_limit && !lmp_triggered {
                    mp.skip_quiets();
                    lmp_triggered = true;
                }
            }

            let step14_ctx = Step14Context {
                pos,
                mv,
                depth: original_depth,
                ply,
                best_value,
                in_check,
                gives_check,
                is_capture,
                lmr_depth,
                mover,
                // SAFETY: cont_history_ptr() が返すポインタは探索中有効。
                cont_history_1: unsafe { cont_hist_ptr_1.as_ref() },
                // SAFETY: cont_history_ptr() が返すポインタは探索中有効。
                cont_history_2: unsafe { cont_hist_ptr_2.as_ref() },
                // NMP verification searchが同一plyでsearch_nodeを再帰呼び出しし、
                // compute_eval_contextがstack[ply].static_evalを上書きする。
                static_eval: st.stack[ply as usize].static_eval,
                alpha,
                best_move,
                pawn_history_index,
                // SE 前に取得（SE の再帰 search_node が同一 ply の stack を上書きするため）
                follow_pv: st.stack[ply as usize].follow_pv,
                pv_node,
            };

            match step14_pruning(ctx, step14_ctx) {
                Step14Outcome::Skip {
                    best_value: updated,
                    quiet_futility,
                } => {
                    inc_stat!(st, move_loop_pruned);
                    if let Some(v) = updated {
                        best_value = v;
                    }
                    if quiet_futility {
                        match ctx.tune_params.quiet_futility_skip {
                            0 => {}
                            1 => mp.skip_non_checking_quiets(),
                            _ => mp.skip_quiets(),
                        }
                    }
                    continue;
                }
                Step14Outcome::Continue => {}
            }

            // =============================================================
            // Singular Extension（Step14の後に実行）
            // =============================================================
            // singular延長をするnodeであるか判定
            // 条件: !rootNode && move == ttMove && !excludedMove
            //       && is_valid(ttValue) && !is_decisive(ttValue) && (ttBound & BOUND_LOWER)
            //       && depth/ttDepth 条件（係数は tune_params 参照）
            if !root_node
                && mv == tt_move
                && excluded_move.is_none()
                && depth
                    >= ctx.tune_params.singular_min_depth_base
                        + ctx.tune_params.singular_min_depth_tt_pv_add * tt_pv as i32
                && tt_value != Value::NONE
                && !tt_value.is_mate_score()
                && tt_bound.is_lower_or_exact()
                && tt_depth >= depth - ctx.tune_params.singular_tt_depth_margin
                && !st.seek_mate
            {
                let singular_beta_margin = (ctx.tune_params.singular_beta_margin_base
                    + ctx.tune_params.singular_beta_margin_tt_pv_non_pv_add
                        * (tt_pv && !pv_node) as i32)
                    * depth
                    / ctx.tune_params.singular_beta_margin_div.max(1);
                let singular_beta = tt_value - Value::new(singular_beta_margin);
                let singular_depth = new_depth / ctx.tune_params.singular_depth_div.max(1);

                // ttMoveを除外して浅い探索を実行
                // 注: 同じplyで再帰呼び出しを行う（do_moveせず同一局面で探索）
                // これによりstack[ply]の一部フィールド（tt_hit, move_count等）が上書きされるが：
                // - tt_pv: excludedMoveがある場合は保持される（probe_transposition内）
                // - tt_hit: 同じ局面なので同じ値になる
                // - move_count: ローカル変数で管理しているため影響なし
                // - その他: ヒューリスティック用途のため多少の誤差は許容される

                let outer_depth_liveness = st.depth_liveness_snapshot(ply);
                st.stack[ply as usize].excluded_move = mv;
                // 除外探索は同じ ply で本線の連鎖を切って読む。
                let outer_critical_ply = st.critical_ply[ply as usize];
                st.critical_ply[ply as usize] = ply;
                let singular_value = Self::search_node::<{ NodeType::NonPV as u8 }>(
                    st,
                    ctx,
                    pos,
                    singular_depth,
                    singular_beta - Value::new(1),
                    singular_beta,
                    ply,
                    cut_node,
                    limits,
                    time_manager,
                );
                st.stack[ply as usize].excluded_move = Move::NONE;
                st.depth_liveness_restore(ply, outer_depth_liveness);
                st.critical_ply[ply as usize] = outer_critical_ply;

                // SE再帰呼び出し内の上方伝播により
                // st.stack[ply].tt_pvが変更される可能性がある。
                // rshogiではローカル変数tt_pvの再読み込みが必要。
                let tt_pv = st.stack[ply as usize].tt_pv;

                if singular_value < singular_beta {
                    inc_stat!(st, singular_extension);
                    // Singular確定 → 延長量を計算
                    let corr_val_adj = eval_ctx.correction_value.abs()
                        / ctx.tune_params.singular_corr_val_adj_div.max(1);
                    // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
                    let tt_move_hist =
                        unsafe { ctx.history.as_ref_unchecked() }.tt_move_history.get() as i32;
                    let double_margin = ctx.tune_params.singular_double_margin_base
                        + ctx.tune_params.singular_double_margin_pv_node * pv_node as i32
                        + ctx.tune_params.singular_double_margin_non_tt_capture
                            * !tt_capture as i32
                        - corr_val_adj
                        + ctx.tune_params.singular_double_margin_tt_move_hist_mult * tt_move_hist
                            / ctx.tune_params.singular_double_margin_tt_move_hist_div.max(1)
                        - (ply > st.root_depth) as i32
                            * ctx.tune_params.singular_double_margin_late_ply_penalty;
                    let triple_margin = ctx.tune_params.singular_triple_margin_base
                        + ctx.tune_params.singular_triple_margin_pv_node * pv_node as i32
                        + ctx.tune_params.singular_triple_margin_non_tt_capture
                            * !tt_capture as i32
                        + ctx.tune_params.singular_triple_margin_tt_pv * tt_pv as i32
                        - corr_val_adj
                        - (ply * 2 > st.root_depth * 3) as i32
                            * ctx.tune_params.singular_triple_margin_late_ply_penalty;

                    extension = (1
                        + (singular_value < singular_beta - Value::new(double_margin)) as i32
                        + (singular_value < singular_beta - Value::new(triple_margin)) as i32)
                        .min(ctx.tune_params.singular_max_extension);

                    // singular確定時にdepthを+1
                    depth += 1;
                } else if singular_value >= beta && !singular_value.is_mate_score() {
                    // Multi-Cut: 他の手もfail highする場合は枝刈り
                    // TTMoveHistoryを更新
                    {
                        // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                        let h = unsafe { ctx.history.as_mut_unchecked() };
                        h.tt_move_history
                            .update(super::tt_history::TTMoveHistory::multi_cut_bonus(depth));
                    }
                    inc_stat!(st, multi_cut);
                    return singular_value;
                } else if tt_value >= beta {
                    // Negative Extension: ttMoveが特別でない場合
                    extension = ctx.tune_params.singular_negative_extension_tt_fail_high;
                } else if cut_node {
                    extension = ctx.tune_params.singular_negative_extension_cut_node;
                }
            }

            // 指し手を実行
            st.stack[ply as usize].current_move = mv;
            st.set_lmr_laterality(ply, move_count);
            let prefetch_history = mv.is_normal();
            if prefetch_history {
                super::search_helpers::prefetch_child_continuation(st, ply, mv);
            }
            do_move_and_push_prefetched(st, pos, mv, gives_check, ctx.eval_hash);
            if prefetch_history {
                ctx.shared.prefetch_child_history(pos, mv);
            }
            // ContHistKey/ContinuationHistoryを設定
            // ⚠ in_checkは親ノードの王手状態を使用（gives_checkではない）
            // PASS は to()/moved_piece_after() が未定義のため、null move と同様に扱う
            if mv.is_pass() {
                clear_cont_history_for_null(st, ctx, ply);
            } else {
                let cont_hist_piece = mv.moved_piece_after();
                let cont_hist_to = mv.to();
                set_cont_history_for_move(
                    st,
                    ctx,
                    ply,
                    in_check,
                    is_capture,
                    cont_hist_piece,
                    cont_hist_to,
                );
            }

            // 延長量をnew_depthに加算（do_moveの後）
            new_depth += extension;

            // =============================================================
            // Late Move Reduction (LMR)
            // =============================================================
            // ttPv大型補正
            // !ttHit 時の tt_depth はスロットの残値。
            let tt_value_higher = tt_value_exceeds(tt_value, alpha);
            let tt_depth_ge = tt_depth >= depth;

            if st.stack[ply as usize].tt_pv {
                r -= ctx.tune_params.lmr_step16_ttpv_sub_base
                    + (pv_node as i32) * ctx.tune_params.lmr_step16_ttpv_sub_pv_node
                    + (tt_value_higher as i32) * ctx.tune_params.lmr_step16_ttpv_sub_tt_value
                    + (tt_depth_ge as i32)
                        * (ctx.tune_params.lmr_step16_ttpv_sub_tt_depth
                            + (cut_node as i32) * ctx.tune_params.lmr_step16_ttpv_sub_cut_node);
            }

            // 基本調整群
            r += ctx.tune_params.lmr_step16_base_add;
            r -= move_count * ctx.tune_params.lmr_step16_move_count_mul;
            r -= eval_ctx.correction_value.abs() / ctx.tune_params.lmr_step16_correction_div.max(1);

            // cut_node
            if cut_node {
                let no_tt_move = !tt_hit || tt_move.is_none();
                r += ctx.tune_params.lmr_step16_cut_node_add
                    + ctx.tune_params.lmr_step16_cut_node_no_tt_add * (no_tt_move as i32);
            }

            // ttCapture
            if tt_capture {
                r += ctx.tune_params.lmr_step16_tt_capture_add;
            }

            // cutoffCnt
            if st.stack[(ply + 1) as usize].cutoff_cnt > 2 {
                r += ctx.tune_params.lmr_step16_cutoff_count_add
                    + (all_node as i32) * ctx.tune_params.lmr_step16_cutoff_count_all_node_add;
            }

            // ttMove
            if mv == tt_move {
                r -= ctx.tune_params.lmr_step16_tt_move_penalty;
            }

            // statScore
            let stat_score = if mv.is_pass() {
                0 // PASS は history がないので還元補正なし
            } else if is_capture {
                let captured = pos.captured_piece();
                let captured_pt = captured.piece_type();
                let moved_piece = mv.moved_piece_after();
                // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
                let hist = unsafe { ctx.history.as_ref_unchecked() }.capture_history.get(
                    moved_piece,
                    mv.to(),
                    captured_pt,
                ) as i32;
                ctx.tune_params.lmr_step16_capture_stat_scale_num * piece_value(captured) / 128
                    + hist
            } else {
                let moved_piece = mv.moved_piece_after();
                // SAFETY: 単一スレッド内で使用、可変参照と同時保持しない
                let main_hist =
                    unsafe { ctx.history.as_ref_unchecked() }.main_history.get(mover, mv) as i32;
                // SAFETY: cont_history_ptr() が返すポインタは探索中有効。
                let cont0 = unsafe { cont_hist_ptr_1.as_ref() }.get(moved_piece, mv.to()) as i32;
                // SAFETY: cont_history_ptr() が返すポインタは探索中有効。
                let cont1 = unsafe { cont_hist_ptr_2.as_ref() }.get(moved_piece, mv.to()) as i32;
                2 * main_hist + cont0 + cont1
            };
            st.stack[ply as usize].stat_score = stat_score;
            r -= stat_score * ctx.tune_params.lmr_step16_stat_score_scale_num / 8192;

            if all_node {
                r += r * ctx.tune_params.lmr_all_node_scale_num
                    / (256 * depth + ctx.tune_params.lmr_all_node_scale_offset);
            }
            if st.seek_mate {
                r = seek_mate_reduction(r, gives_check);
            }

            // =============================================================
            // 探索
            // =============================================================
            let pass_bonus = if mv.is_pass() {
                get_scaled_pass_move_bonus(pos.game_ply())
            } else {
                0
            };
            let mut value = if pass_bonus != 0 {
                if mv == tt_move
                    && ((tt_value != Value::NONE && tt_value.is_mate_score() && tt_depth > 0)
                        || (tt_depth > 1 && st.root_depth > 8))
                {
                    new_depth = new_depth.max(1);
                }
                st.stack[ply as usize].reduction = 0;
                st.set_child_follow_pv(ply, mv);
                st.set_child_critical_ply(ply, true);
                -Self::search_node::<{ NodeType::PV as u8 }>(
                    st,
                    ctx,
                    pos,
                    new_depth,
                    -Value::INFINITE,
                    Value::INFINITE,
                    ply + 1,
                    false,
                    limits,
                    time_manager,
                )
            } else if depth >= 2 && move_count > 1 {
                inc_stat!(st, lmr_applied);
                // 横の距離と本線の連鎖の項は縮めて読む深さだけに効かせ、Step18 の閾値には入れない。
                if !pv_node {
                    r += ctx.tune_params.lmr_laterality_mult * st.lmr_laterality[ply as usize]
                        - ctx.tune_params.lmr_laterality_base;
                }
                r -= ctx.tune_params.lmr_chain_mult
                    * (ply - st.critical_ply[ply as usize]).min(ctx.tune_params.lmr_chain_cap);
                // d = max(1, min(newDepth - r/1024, newDepth + 2)) + PvNode
                // 内側のmax(1, ...)で1以上が保証され、pv_node(0or1)加算で減ることはない
                let d = std::cmp::max(1, std::cmp::min(new_depth - r / 1024, new_depth + 2))
                    + pv_node as i32;

                // LMR統計: 削減量と新深度を記録
                #[cfg(feature = "search-stats")]
                {
                    // r/1024のヒストグラム（15以上は15+にまとめる）
                    let reduction = (r / 1024).max(0) as usize;
                    let reduction_idx = reduction.min(15);
                    st.stats.lmr_reduction_histogram[reduction_idx] += 1;
                    // 新深度のヒストグラム
                    let new_depth_idx = (d as usize).min(STATS_MAX_DEPTH - 1);
                    st.stats.lmr_new_depth_histogram[new_depth_idx] += 1;
                }

                // depth 1への遷移を追跡
                #[cfg(feature = "search-stats")]
                if d == 1 {
                    let parent_depth_idx = (depth as usize).min(STATS_MAX_DEPTH - 1);
                    st.stats.lmr_to_depth1_from[parent_depth_idx] += 1;
                }

                // cut_node 分析
                #[cfg(feature = "search-stats")]
                {
                    if cut_node {
                        st.stats.lmr_cut_node_applied += 1;
                        if d == 1 {
                            st.stats.lmr_cut_node_to_depth1 += 1;
                        }
                    } else {
                        st.stats.lmr_non_cut_node_applied += 1;
                        if d == 1 {
                            st.stats.lmr_non_cut_node_to_depth1 += 1;
                        }
                    }
                }

                let reduction_from_parent = new_depth - d;
                st.stack[ply as usize].reduction = reduction_from_parent;
                st.set_child_follow_pv(ply, mv);
                st.set_child_critical_ply(ply, false);
                let mut value = -Self::search_node::<{ NodeType::NonPV as u8 }>(
                    st,
                    ctx,
                    pos,
                    d,
                    -alpha - Value::new(1),
                    -alpha,
                    ply + 1,
                    true,
                    limits,
                    time_manager,
                );
                st.stack[ply as usize].reduction = 0;

                if value > alpha {
                    let deeper_threshold = ctx.tune_params.lmr_research_deeper_base
                        + ctx.tune_params.lmr_research_deeper_depth_mul * new_depth;
                    let do_deeper =
                        d < new_depth && value > (best_value + Value::new(deeper_threshold));
                    let do_shallower = value
                        < best_value + Value::new(ctx.tune_params.lmr_research_shallower_threshold);

                    new_depth += do_deeper as i32 - do_shallower as i32;

                    if new_depth > d {
                        inc_stat!(st, lmr_research);
                        st.set_child_follow_pv(ply, mv);
                        st.set_child_critical_ply(ply, true);
                        value = -Self::search_node::<{ NodeType::NonPV as u8 }>(
                            st,
                            ctx,
                            pos,
                            new_depth,
                            -alpha - Value::new(1),
                            -alpha,
                            ply + 1,
                            !cut_node,
                            limits,
                            time_manager,
                        );
                    }

                    // fail high後にcontHistを更新
                    // PASS は履歴の対象外なのでスキップ
                    if !mv.is_pass() {
                        let moved_piece = mv.moved_piece_after();
                        let to_sq = mv.to();
                        for offset in 1..=6 {
                            if st.stack[ply as usize].in_check && offset > 2 {
                                break;
                            }
                            let weight = match offset {
                                1 => ctx.tune_params.fail_high_continuation_weight_1,
                                2 => ctx.tune_params.fail_high_continuation_weight_2,
                                3 => ctx.tune_params.fail_high_continuation_weight_3,
                                4 => ctx.tune_params.fail_high_continuation_weight_4,
                                5 => ctx.tune_params.fail_high_continuation_weight_5,
                                6 => ctx.tune_params.fail_high_continuation_weight_6,
                                _ => 0,
                            };
                            let idx = ply - offset;
                            if idx < 0 {
                                break;
                            }
                            // SAFETY: idx >= 0 は上のガードで保証。idx < ply < MAX_PLY < STACK_SIZE。
                            if let Some(key) =
                                unsafe { st.stack.get_unchecked(idx as usize) }.cont_hist_key
                            {
                                // null move ply はスキップ
                                if key.piece.is_none() {
                                    continue;
                                }
                                let in_check_idx = key.in_check as usize;
                                let capture_idx = key.capture as usize;
                                let bonus =
                                    ctx.tune_params.fail_high_continuation_base_num * weight / 1024
                                        + if offset < 2 {
                                            ctx.tune_params.fail_high_continuation_near_ply_offset
                                        } else {
                                            0
                                        };
                                {
                                    // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                                    let h = unsafe { ctx.history.as_mut_unchecked() };
                                    h.continuation_history[in_check_idx][capture_idx].update(
                                        key.piece,
                                        key.to,
                                        moved_piece,
                                        to_sq,
                                        bonus,
                                    );
                                }
                            }
                        }
                    }
                    // beta cutoff 時の cutoff_cnt 更新は Step 20 のスコア更新で実施
                } else if value > alpha && value < best_value + Value::new(9) {
                    new_depth -= 1;
                }

                if pv_node && (move_count == 1 || value > alpha) {
                    // ttMove由来のnewDepth下限補正
                    if mv == tt_move
                        && ((tt_value != Value::NONE && tt_value.is_mate_score() && tt_depth > 0)
                            || (tt_depth > 1 && st.root_depth > 8))
                    {
                        new_depth = new_depth.max(1);
                    }
                    st.stack[ply as usize].reduction = 0;
                    st.set_child_follow_pv(ply, mv);
                    st.set_child_critical_ply(ply, true);
                    -Self::search_node::<{ NodeType::PV as u8 }>(
                        st,
                        ctx,
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        ply + 1,
                        false,
                        limits,
                        time_manager,
                    )
                } else {
                    value
                }
            } else if !pv_node || move_count > 1 {
                // Zero window search
                let mut non_lmr_depth = new_depth;
                if tt_move.is_none() {
                    r += ctx.tune_params.full_depth_no_tt_add;
                }
                non_lmr_depth -= (r > ctx.tune_params.full_depth_r_threshold1) as i32;
                non_lmr_depth -=
                    (r > ctx.tune_params.full_depth_r_threshold2 && new_depth > 2) as i32;

                st.stack[ply as usize].reduction = 0;
                st.set_child_follow_pv(ply, mv);
                st.set_child_critical_ply(ply, move_count == 1);
                let mut value = -Self::search_node::<{ NodeType::NonPV as u8 }>(
                    st,
                    ctx,
                    pos,
                    non_lmr_depth,
                    -alpha - Value::new(1),
                    -alpha,
                    ply + 1,
                    !cut_node,
                    limits,
                    time_manager,
                );
                st.stack[ply as usize].reduction = 0;

                // PvNodeでは zero-window で alpha を超えたら full PV再探索する。
                if pv_node && value > alpha {
                    // ttMove由来のnewDepth下限補正
                    if mv == tt_move
                        && ((tt_value != Value::NONE && tt_value.is_mate_score() && tt_depth > 0)
                            || (tt_depth > 1 && st.root_depth > 8))
                    {
                        new_depth = new_depth.max(1);
                    }
                    st.stack[ply as usize].reduction = 0;
                    st.set_child_follow_pv(ply, mv);
                    st.set_child_critical_ply(ply, true);
                    value = -Self::search_node::<{ NodeType::PV as u8 }>(
                        st,
                        ctx,
                        pos,
                        new_depth,
                        -beta,
                        -alpha,
                        ply + 1,
                        false,
                        limits,
                        time_manager,
                    );
                    st.stack[ply as usize].reduction = 0;
                }

                value
            } else {
                // Full window search
                // ttMove由来のnewDepth下限補正
                if mv == tt_move
                    && ((tt_value != Value::NONE && tt_value.is_mate_score() && tt_depth > 0)
                        || (tt_depth > 1 && st.root_depth > 8))
                {
                    new_depth = new_depth.max(1);
                }

                st.stack[ply as usize].reduction = 0;
                st.set_child_follow_pv(ply, mv);
                st.set_child_critical_ply(ply, true);
                -Self::search_node::<{ NodeType::PV as u8 }>(
                    st,
                    ctx,
                    pos,
                    new_depth,
                    -beta,
                    -alpha,
                    ply + 1,
                    false,
                    limits,
                    time_manager,
                )
            };
            nnue_pop(st);

            pos.undo_move(mv);

            if st.abort {
                return Value::ZERO;
            }
            value = apply_pass_move_bonus(value, pass_bonus);

            // =============================================================
            // スコア更新
            // =============================================================
            // Lazy SMP多様化のため、リーフ付近で同点の手を確率的に昇格させる
            let inc = Value::new(
                if value == best_value
                    && ply + 2 >= st.root_depth
                    && (st.nodes as i32 & 14) == 0
                    && !Value::new(value.raw().abs() + 1).is_win()
                {
                    1
                } else {
                    0
                },
            );

            if value + inc > best_value {
                best_value = value;

                if value + inc > alpha {
                    best_move = mv;
                    // PV更新
                    if pv_node {
                        st.pv_table.update(ply as usize, mv);
                    }

                    if value >= beta {
                        // extension < 2 または PvNode の場合のみインクリメント
                        st.stack[ply as usize].cutoff_cnt += (extension < 2 || pv_node) as i32;
                        // Move Ordering品質統計
                        inc_stat_by_depth!(st, cutoff_by_depth, depth);
                        if move_count == 1 {
                            inc_stat_by_depth!(st, first_move_cutoff_by_depth, depth);
                        }
                        // カットオフ時のmove_count統計
                        #[cfg(feature = "search-stats")]
                        {
                            let d = (depth as usize).min(STATS_MAX_DEPTH - 1);
                            st.stats.move_count_sum_by_depth[d] += move_count as u64;
                        }
                        break;
                    }
                    // fail-high しなかったとき、後続手に対して探索深さをやや下げる。
                    if depth > 2 && depth < 14 && !value.is_mate_score() {
                        depth -= 2;
                    }
                    // fail-high しなかった場合のみ alpha を更新する。
                    alpha = value;
                }
            }

            // 非best手のトラッキング
            // bestMoveはループ中に更新されるため、alpha更新した手は除外される
            // moveCount <= SEARCHEDLIST_CAPACITY(32) の制限
            if mv != best_move && !mv.is_pass() && move_count <= SEARCHED_MOVES_CAPACITY as i32 {
                if is_capture {
                    captures_tried.push(mv);
                } else {
                    quiets_tried.push(mv);
                }
            }
        }

        // fail-high のときは lower bound の過大化を抑えるため
        // best_value を beta 側へ寄せてから後段の更新に渡す。
        // 注: moveCount check の前に実行する
        if best_value >= beta && !best_value.is_mate_score() && !alpha.is_mate_score() {
            best_value = Value::new((best_value.raw() * depth + beta.raw()) / (depth + 1).max(1));
        }

        // =================================================================
        // 合法手なしの敗北判定 + History更新
        // =================================================================
        // if-else チェイン
        // moveCount == 0: bestValue を設定して関数末尾までフォールスルー
        //   → tt_pv 伝播・TT store が正しく実行されるようにする（早期 return 禁止）
        // else if bestMove: update_all_stats
        // else if: prior countermove bonus
        if move_count == 0 {
            // excludedMoveがある場合は単にalphaを返す（詰みとは判定しない）
            // 将棋では王手の有無にかかわらず合法手なしは負け。
            best_value = if excluded_move.is_some() {
                alpha
            } else {
                Value::mated_in(ply)
            };
        } else if best_move.is_some() && !best_move.is_pass() {
            // =================================================================
            // History更新（update_all_stats）
            // =================================================================
            // bestMoveがある場合は常にupdate_all_statsを呼ぶ
            // PASS は history_index() が未定義のためスキップ
            let is_best_capture = pos.capture_stage(best_move);
            let is_tt_move = best_move == tt_move;
            // bonus = min(121*depth-77, 1633) + 375*(bestMove==ttMove)
            //         + parentStatScore * num/8192、非PVではさらに探索済み手数でスケール
            let parent_stat_score = if ply >= 1 {
                st.stack[(ply - 1) as usize].stat_score
            } else {
                0
            };
            // 静的評価が最善値を予見できなかったノードの結果は、深く読んだものとして強く反映する。
            let history_depth = depth
                + ctx.tune_params.hist_surprise_depth_add
                    * (!in_check && st.stack[ply as usize].static_eval <= best_value) as i32;
            let mut bonus = stat_bonus(history_depth, is_tt_move, ctx.tune_params)
                + parent_stat_score * ctx.tune_params.stat_bonus_parent_stat_num / 8192;
            if !pv_node {
                let searched_count = quiets_tried.len() + captures_tried.len();
                bonus += ((bonus as i64)
                    * searched_count as i64
                    * ctx.tune_params.update_all_stats_searched_count_num as i64
                    / (256 * 1024)) as i32;
            }
            // malus = min(825*depth-196, 2159) - 16*moveCount
            let malus = stat_malus(history_depth, move_count, ctx.tune_params);
            let us = pos.side_to_move();
            let pawn_key_idx = ctx.shared.pawn_history_index(pos.pawn_key());

            // best_moveの駒情報を取得
            let best_moved_pc = pos.moved_piece(best_move);
            let best_cont_pc = if best_move.is_promotion() {
                best_moved_pc.promote().unwrap_or(best_moved_pc)
            } else {
                best_moved_pc
            };
            let best_to = best_move.to();

            // 王手中は1,2手前のみ
            let max_ply_back = if in_check { 2 } else { 6 };

            if !is_best_capture {
                // Quiet手がbest: update_quiet_histories(bestMove, bonus * 881 / 1024)相当
                // bonus * 881 / 1024をベースに各historyを更新
                let scaled_bonus =
                    bonus * ctx.tune_params.update_all_stats_quiet_bonus_scale_num / 1024;

                // 他のquiet手にはペナルティ (適用手ごとに decay_num/1024 で幾何減衰)
                // update_quiet_histories(move, -quietMalus * 1083 / 1024)
                let scaled_malus =
                    malus * ctx.tune_params.update_all_stats_quiet_malus_scale_num / 1024;

                // History更新をまとめて実行
                {
                    // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                    let h = unsafe { ctx.history.as_mut_unchecked() };
                    // MainHistory: そのまま渡す
                    h.main_history.update(us, best_move, scaled_bonus);
                    update_king_relative_history(
                        h,
                        ctx.tune_params,
                        pos,
                        best_cont_pc,
                        best_to,
                        scaled_bonus,
                    );

                    // LowPlyHistory: bonus * 761 / 1024
                    if ply < LOW_PLY_HISTORY_SIZE as i32 {
                        let low_ply_bonus = low_ply_history_bonus(scaled_bonus, ctx.tune_params);
                        h.low_ply_history.update(ply as usize, best_move, low_ply_bonus);
                    }

                    // ContinuationHistory: (bonus * 955 / 1024) * weight / 1024 + 88*(i<2)
                    // update_quiet_histories → update_continuation_histories
                    let cont_scaled_bonus =
                        scaled_bonus * ctx.tune_params.continuation_history_multiplier / 1024;
                    for ply_back in 1..=6 {
                        if ply_back > max_ply_back {
                            continue;
                        }
                        let weight = continuation_history_weight(ctx.tune_params, ply_back);
                        if ply >= ply_back as i32 {
                            let prev_ply = (ply - ply_back as i32) as usize;
                            // SAFETY: prev_ply = ply - ply_back。ply < MAX_PLY かつ ply_back >= 1
                            //         なので prev_ply < MAX_PLY - 1 < STACK_SIZE。
                            if let Some(key) =
                                unsafe { st.stack.get_unchecked(prev_ply) }.cont_hist_key
                            {
                                // null move ply はスキップ
                                if key.piece.is_none() {
                                    continue;
                                }
                                let in_check_idx = key.in_check as usize;
                                let capture_idx = key.capture as usize;
                                let weighted_bonus = continuation_history_bonus_with_offset(
                                    cont_scaled_bonus * weight / 1024,
                                    ply_back,
                                    ctx.tune_params,
                                );
                                h.continuation_history[in_check_idx][capture_idx].update(
                                    key.piece,
                                    key.to,
                                    best_cont_pc,
                                    best_to,
                                    weighted_bonus,
                                );
                            }
                        }
                    }

                    // PawnHistory: bonus * (pos ? 850 : 550) / 1024
                    let pawn_bonus = pawn_history_bonus(scaled_bonus, ctx.tune_params);
                    ctx.shared.update_pawn_history(pawn_key_idx, best_cont_pc, best_to, pawn_bonus);

                    // quiets_triedはbestMove追加段階で除外済みのため
                    // ペナルティループでの重複チェックは不要
                    let mut actual_malus = scaled_malus;
                    for &m in quiets_tried.iter() {
                        actual_malus = actual_malus
                            * ctx.tune_params.update_all_stats_quiet_malus_decay_num
                            / 1024;
                        // MainHistory
                        h.main_history.update(us, m, -actual_malus);

                        // LowPlyHistory
                        if ply < LOW_PLY_HISTORY_SIZE as i32 {
                            let low_ply_malus =
                                low_ply_history_bonus(-actual_malus, ctx.tune_params);
                            h.low_ply_history.update(ply as usize, m, low_ply_malus);
                        }

                        // ContinuationHistory/PawnHistoryへのペナルティで必要な情報
                        let moved_pc = pos.moved_piece(m);
                        let cont_pc = if m.is_promotion() {
                            moved_pc.promote().unwrap_or(moved_pc)
                        } else {
                            moved_pc
                        };
                        let to = m.to();
                        update_king_relative_history(
                            h,
                            ctx.tune_params,
                            pos,
                            cont_pc,
                            to,
                            -actual_malus,
                        );

                        // ContinuationHistoryへのペナルティ
                        // -actualMalus * 955/1024 * weight/1024 + 88*(i<2) (actualMalus は幾何減衰済み)
                        let cont_scaled_malus =
                            -actual_malus * ctx.tune_params.continuation_history_multiplier / 1024;
                        for ply_back in 1..=6 {
                            if ply_back > max_ply_back {
                                continue;
                            }
                            let weight = continuation_history_weight(ctx.tune_params, ply_back);
                            if ply >= ply_back as i32 {
                                let prev_ply = (ply - ply_back as i32) as usize;
                                // SAFETY: prev_ply = ply - ply_back < MAX_PLY < STACK_SIZE。
                                if let Some(key) =
                                    unsafe { st.stack.get_unchecked(prev_ply) }.cont_hist_key
                                {
                                    // null move ply はスキップ
                                    if key.piece.is_none() {
                                        continue;
                                    }
                                    let in_check_idx = key.in_check as usize;
                                    let capture_idx = key.capture as usize;
                                    let weighted_malus = continuation_history_bonus_with_offset(
                                        cont_scaled_malus * weight / 1024,
                                        ply_back,
                                        ctx.tune_params,
                                    );
                                    h.continuation_history[in_check_idx][capture_idx].update(
                                        key.piece,
                                        key.to,
                                        cont_pc,
                                        to,
                                        weighted_malus,
                                    );
                                }
                            }
                        }

                        // PawnHistoryへのペナルティ
                        let pawn_malus = pawn_history_bonus(-actual_malus, ctx.tune_params);
                        ctx.shared.update_pawn_history(pawn_key_idx, cont_pc, to, pawn_malus);
                    }
                }
            } else {
                // 捕獲手がbest: captureHistoryを更新
                let captured_pt = pos.piece_on(best_to).piece_type();
                // captureHistory best moveにスケーリング適用
                {
                    // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                    let h = unsafe { ctx.history.as_mut_unchecked() };
                    h.capture_history.update(
                        best_cont_pc,
                        best_to,
                        captured_pt,
                        bonus * ctx.tune_params.update_all_stats_capture_bonus_scale_num / 1024,
                    );
                }
            }

            // captures_triedはbestMove追加段階で除外済みのため
            // ペナルティループでの重複チェックは不要
            {
                // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                let h = unsafe { ctx.history.as_mut_unchecked() };
                for &m in captures_tried.iter() {
                    let moved_pc = pos.moved_piece(m);
                    let cont_pc = if m.is_promotion() {
                        moved_pc.promote().unwrap_or(moved_pc)
                    } else {
                        moved_pc
                    };
                    let to = m.to();
                    let captured_pt = pos.piece_on(to).piece_type();
                    // captureHistory << -captureMalus * 1431 / 1024
                    h.capture_history.update(
                        cont_pc,
                        to,
                        captured_pt,
                        -malus * ctx.tune_params.update_all_stats_capture_malus_scale_num / 1024,
                    );
                }
            }

            // quiet early refutationペナルティ
            // 条件: prevSq != SQ_NONE && (ss-1)->moveCount == 1 + (ss-1)->ttHit && !pos.captured_piece()
            // 処理: update_continuation_histories(ss - 1, pos.piece_on(prevSq), prevSq, -captureMalus * 622 / 1024)
            if ply >= 1 {
                let prev_ply = (ply - 1) as usize;
                let prev_move_count = st.stack[prev_ply].move_count;
                let prev_tt_hit = st.stack[prev_ply].tt_hit;
                // !pos.captured_piece() = 現在の局面で駒が取られていない
                if prev_move_count == 1 + (prev_tt_hit as i32)
                    && pos.captured_piece() == Piece::NONE
                    && let Some(key) = st.stack[prev_ply].cont_hist_key
                {
                    // null move ply はスキップ (prevSq != SQ_NONE)
                    if !key.piece.is_none() {
                        let prev_sq = key.to;
                        let prev_piece = pos.piece_on(prev_sq);
                        // update_continuation_histories(ss - 1, ...)を呼ぶ
                        // = 過去1-6手分全てに weight と +80 オフセット付きで更新
                        let penalty_base = -malus
                            * ctx.tune_params.update_all_stats_early_refutation_penalty_scale_num
                            / 1024;
                        // update_continuation_histories(ss - 1, ...) で (ss - 1)->inCheck を参照
                        let prev_in_check = st.stack[prev_ply].in_check;
                        let prev_max_ply_back = if prev_in_check { 2 } else { 6 };

                        {
                            // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                            let h = unsafe { ctx.history.as_mut_unchecked() };
                            for ply_back in 1..=6 {
                                if ply_back > prev_max_ply_back {
                                    continue;
                                }
                                let weight = continuation_history_weight(ctx.tune_params, ply_back);
                                // ss - 1 からさらに ply_back 手前 = ply - 1 - ply_back
                                let target_ply = ply - 1 - ply_back as i32;
                                if target_ply >= 0
                                    && let Some(target_key) =
                                        st.stack[target_ply as usize].cont_hist_key
                                {
                                    // null move ply はスキップ
                                    if target_key.piece.is_none() {
                                        continue;
                                    }
                                    let in_check_idx = target_key.in_check as usize;
                                    let capture_idx = target_key.capture as usize;
                                    // 88 * (i < 2) → ply_back=1 のみ
                                    let weighted_penalty = penalty_base * weight / 1024
                                        + if ply_back < 2 {
                                            ctx.tune_params.continuation_history_near_ply_offset
                                        } else {
                                            0
                                        };
                                    h.continuation_history[in_check_idx][capture_idx].update(
                                        target_key.piece,
                                        target_key.to,
                                        prev_piece,
                                        prev_sq,
                                        weighted_penalty,
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // TTMoveHistory更新（非PVノードのみ）
            // ttMoveHistory << (bestMove == ttData.move ? 809 : -865)
            // tt_moveがNONEでも-865のmalusを適用する
            if !pv_node {
                let bonus = if best_move == tt_move {
                    ctx.tune_params.tt_move_history_bonus
                } else {
                    ctx.tune_params.tt_move_history_malus
                };
                // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                unsafe { ctx.history.as_mut_unchecked() }.tt_move_history.update(bonus);
            }
        }
        // =================================================================
        // Prior Countermove Bonus（fail low時の前の手にボーナス）
        // =================================================================
        else if ply >= 1 {
            let prev_ply = (ply - 1) as usize;
            if let Some(prev_key) = st.stack[prev_ply].cont_hist_key {
                // null move ply はスキップ (prevSq != SQ_NONE)
                if !prev_key.piece.is_none() {
                    let prior_capture = prev_key.capture;
                    let prev_sq = prev_key.to;

                    if !prior_capture {
                        // Prior quiet countermove bonus
                        let parent_stat_score = st.stack[prev_ply].stat_score;
                        let parent_move_count = st.stack[prev_ply].move_count;
                        let parent_in_check = st.stack[prev_ply].in_check;
                        let parent_static_eval = st.stack[prev_ply].static_eval;
                        let static_eval = st.stack[ply as usize].static_eval;

                        // bonusScale計算
                        let mut bonus_scale: i32 =
                            ctx.tune_params.prior_quiet_countermove_bonus_scale_base;
                        bonus_scale -= parent_stat_score
                            / ctx.tune_params.prior_quiet_countermove_parent_stat_div.max(1);
                        bonus_scale += (ctx.tune_params.prior_quiet_countermove_depth_mul * depth)
                            .min(ctx.tune_params.prior_quiet_countermove_depth_cap);
                        bonus_scale += ctx.tune_params.prior_quiet_countermove_move_count_bonus
                            * (parent_move_count > 8) as i32;
                        // VALUE_NONEガードなし
                        // 王手時 staticEval = VALUE_NONE(32002) → in_check=true で条件自体が偽
                        bonus_scale += ctx.tune_params.prior_quiet_countermove_eval_bonus
                            * (!in_check
                                && best_value
                                    <= static_eval
                                        - Value::new(
                                            ctx.tune_params.prior_quiet_countermove_eval_margin,
                                        )) as i32;
                        bonus_scale += ctx.tune_params.prior_quiet_countermove_parent_eval_bonus
                            * (!parent_in_check
                                && best_value
                                    <= -parent_static_eval
                                        - Value::new(
                                            ctx.tune_params
                                                .prior_quiet_countermove_parent_eval_margin,
                                        )) as i32;
                        bonus_scale = bonus_scale.max(0);

                        // 値域: bonus_scale ≥ 0, min(...) ∈ [52, 1365] (depth>=1)
                        // i64で計算してオーバーフローを防止
                        let scaled_bonus =
                            (ctx.tune_params.prior_quiet_countermove_scaled_depth_mul * depth
                                + ctx.tune_params.prior_quiet_countermove_scaled_offset)
                                .min(ctx.tune_params.prior_quiet_countermove_scaled_cap)
                                as i64
                                * bonus_scale as i64;

                        // continuation history更新
                        // update_continuation_histories(ss - 1, pos.piece_on(prevSq), prevSq, scaledBonus * 400 / 32768)
                        // 注: prev_sq は cont_hist_key.to（do_move後に設定）なので、
                        //     この時点で prev_piece != NONE が保証される
                        let prev_piece = pos.piece_on(prev_sq);
                        let prev_max_ply_back = if parent_in_check { 2 } else { 6 };
                        let cont_bonus = (scaled_bonus
                            * ctx.tune_params.prior_quiet_countermove_cont_scale_num as i64
                            / 32768) as i32;

                        // main history更新
                        // mainHistory[~us][((ss - 1)->currentMove).raw()] << scaledBonus * 220 / 32768
                        let prev_move = st.stack[prev_ply].current_move;
                        let main_bonus = (scaled_bonus
                            * ctx.tune_params.prior_quiet_countermove_main_scale_num as i64
                            / 32768) as i32;
                        // 注: 前の手なので手番は!pos.side_to_move()
                        let opponent = !pos.side_to_move();

                        // pawn history更新（歩以外かつ成りでない場合）
                        // if (type_of(pos.piece_on(prevSq)) != PAWN && ((ss - 1)->currentMove).type_of() != PROMOTION)
                        let pawn_key_idx = ctx.shared.pawn_history_index(pos.pawn_key());
                        let pawn_bonus = (scaled_bonus
                            * ctx.tune_params.prior_quiet_countermove_pawn_scale_num as i64
                            / 32768) as i32;
                        let update_pawn =
                            prev_piece.piece_type() != PieceType::Pawn && !prev_move.is_promotion();

                        {
                            // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                            let h = unsafe { ctx.history.as_mut_unchecked() };
                            for ply_back in 1..=6 {
                                if ply_back > prev_max_ply_back {
                                    continue;
                                }
                                let weight = continuation_history_weight(ctx.tune_params, ply_back);
                                // ss - 1 からさらに ply_back 手前 = ply - 1 - ply_back
                                let target_ply = ply - 1 - ply_back as i32;
                                if target_ply >= 0
                                    && let Some(target_key) =
                                        st.stack[target_ply as usize].cont_hist_key
                                {
                                    // null move ply はスキップ
                                    if target_key.piece.is_none() {
                                        continue;
                                    }
                                    let in_check_idx = target_key.in_check as usize;
                                    let capture_idx = target_key.capture as usize;
                                    // 88 * (i < 2) → ply_back=1 のみ
                                    let weighted_bonus = cont_bonus * weight / 1024
                                        + if ply_back < 2 {
                                            ctx.tune_params.continuation_history_near_ply_offset
                                        } else {
                                            0
                                        };
                                    h.continuation_history[in_check_idx][capture_idx].update(
                                        target_key.piece,
                                        target_key.to,
                                        prev_piece,
                                        prev_sq,
                                        weighted_bonus,
                                    );
                                }
                            }

                            h.main_history.update(opponent, prev_move, main_bonus);
                            update_king_relative_history(
                                h,
                                ctx.tune_params,
                                pos,
                                prev_piece,
                                prev_sq,
                                main_bonus,
                            );

                            if update_pawn {
                                ctx.shared.update_pawn_history(
                                    pawn_key_idx,
                                    prev_piece,
                                    prev_sq,
                                    pawn_bonus,
                                );
                            }
                        }
                    } else {
                        // Prior capture countermove bonus
                        // 注: prev_sq は cont_hist_key.to（do_move後に設定）なので prev_piece は有効
                        let prev_piece = pos.piece_on(prev_sq);
                        let captured_piece = pos.captured_piece();
                        // assert(capturedPiece != NO_PIECE)
                        debug_assert!(
                            captured_piece != Piece::NONE,
                            "prior_capture is true but captured_piece is NONE"
                        );
                        if captured_piece != Piece::NONE {
                            // SAFETY: 単一スレッド内で使用、他の参照と同時保持しない
                            unsafe { ctx.history.as_mut_unchecked() }.capture_history.update(
                                prev_piece,
                                prev_sq,
                                captured_piece.piece_type(),
                                ctx.tune_params.prior_capture_countermove_bonus,
                            );
                        }
                    }
                }
            }
        }

        // =================================================================
        // ttPv の上方伝播
        // =================================================================
        // fail low 時、親ノードが PV ライン上だったなら現ノードも PV ライン上として扱う。
        // これにより LMR の reduction 調整や Futility Pruning の抑制が適切に機能する。
        if best_value <= alpha {
            st.stack[ply as usize].tt_pv = st.stack[ply as usize].tt_pv
                || if ply >= 1 {
                    st.stack[(ply - 1) as usize].tt_pv
                } else {
                    false
                };
        }

        // =================================================================
        // 置換表更新
        // =================================================================
        // excludedMoveがある場合は置換表に書き込まない
        // 同一局面で異なるexcludedMoveを持つ局面が同じhashkeyを持つため
        if excluded_move.is_none() {
            let bound = if best_value >= beta {
                Bound::Lower
            } else if pv_node && best_move.is_some() {
                Bound::Exact
            } else {
                Bound::Upper
            };
            let stored_depth = if move_count != 0 {
                depth
            } else {
                (depth + 6).min(MAX_PLY - 1)
            };

            #[cfg(feature = "tt-trace")]
            let allow_write = ctx.allow_tt_write
                && helper_tt_write_enabled_for_depth(ctx.thread_id, bound, stored_depth);
            #[cfg(not(feature = "tt-trace"))]
            let allow_write = ctx.allow_tt_write;
            if allow_write
                && tt_ctx.writer.write(
                    tt_ctx.key,
                    value_to_tt(best_value, ply),
                    st.stack[ply as usize].tt_pv,
                    bound,
                    stored_depth,
                    best_move,
                    eval_ctx.unadjusted_static_eval,
                    ctx.tt.generation(),
                )
            {
                #[cfg(feature = "tt-trace")]
                maybe_trace_tt_write(TtWriteTrace {
                    stage: "ab_store",
                    thread_id: ctx.thread_id,
                    ply,
                    key: tt_ctx.key,
                    depth: stored_depth,
                    bound,
                    is_pv: st.stack[ply as usize].tt_pv,
                    tt_move: best_move,
                    stored_value: value_to_tt(best_value, ply),
                    eval: eval_ctx.unadjusted_static_eval,
                    root_move: if ply >= 1 {
                        st.stack[0].current_move
                    } else {
                        Move::NONE
                    },
                });
                inc_stat_by_depth!(st, tt_write_by_depth, stored_depth);
                save_move_order_hint(ctx.tt, pos, ctx.tune_params, best_move);
            }
        }

        // CorrectionHistoryの更新
        // 条件: !inCheck && !(bestMove && capture(bestMove))
        //        && (bestValue > staticEval) == bool(bestMove)
        // bestMove有無で除数が異なる（有: /10, 無: /8）
        // ttPv伝播・TT保存の後に更新する。
        if !(in_check || best_move.is_some() && pos.is_capture(best_move))
            && (best_value > st.stack[ply as usize].static_eval) == best_move.is_some()
        {
            let static_eval = st.stack[ply as usize].static_eval;
            let divisor = if best_move.is_some() { 10 } else { 8 };
            let bonus = ((best_value.raw() - static_eval.raw()) * depth / divisor)
                .clamp(-CORRECTION_HISTORY_LIMIT / 4, CORRECTION_HISTORY_LIMIT / 4);
            update_correction_history(st, ctx, pos, ply, bonus);
        }

        best_value
    }
}

// SAFETY: SearchWorkerは単一スレッドで使用される前提。
//
// 1. `cont_history_ptr` / `cont_correction_ptr`（StackArray内の各Stack）:
//    `self.history`が所有するcontinuation history / correction history内のテーブルへの参照である。
//    HistoryCell本体はBox allocation内にあり、SearchWorkerがスレッド間でmoveされても再配置されない。
//    ワーカーは移動先の単一スレッドだけで使用するため、データ競合も発生しない。
//
unsafe impl Send for SearchWorker {}

/// 完了した PASS の有限スコアだけに加算し、詰み領域へ入れない。
#[inline]
pub(super) fn apply_pass_move_bonus(value: Value, bonus: i32) -> Value {
    if bonus == 0 || value.is_mate_score() {
        return value;
    }
    let limit = Value::MATE_IN_MAX_PLY.raw() - 1;
    Value::new(value.raw().saturating_add(bonus).clamp(-limit, limit))
}

#[cfg(all(
    test,
    feature = "halfkx-arch",
    not(feature = "nnue-runtime-dimensions")
))]
#[path = "finny_search_tests.rs"]
mod finny_search_tests;
