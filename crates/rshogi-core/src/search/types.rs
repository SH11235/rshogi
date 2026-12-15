//! 探索で使用する基本型
//!
//! - `NodeType`: ノードの種類（Root, PV, NonPV）
//! - `Stack`: 探索スタック
//! - `PvTable`: PV 三角配列（ヒープ割り当てなし）
//! - `RootMove`: ルート手の情報
//! - `RootMoves`: ルート手のリスト

use crate::movegen::{MoveList, generate_legal_all_with_pass, generate_legal_with_pass};
use crate::position::Position;
use crate::types::{Bound, MAX_PLY, Move, Piece, RepetitionState, Square, Value};

use super::history::{CorrectionPieceToHistory, PieceToHistory};
use std::ptr::NonNull;

// =============================================================================
// PvTable（PV 三角配列）
// =============================================================================

/// PV サイズ上限（MAX_PLY + 1）
const PV_SIZE: usize = MAX_PLY as usize + 1;

/// PV 三角配列
///
/// 各 ply の PV を固定長配列で保持し、`Vec<Move>` のヒープ割り当てを回避する。
/// `table[ply][0..len[ply]]` が ply の PV ライン。
/// `update(ply, mv)` で `table[ply] = [mv] + table[ply+1]` にコピー。
pub struct PvTable {
    table: Box<[[Move; PV_SIZE]; PV_SIZE]>,
    len: [usize; PV_SIZE],
}

impl Default for PvTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PvTable {
    /// 新しい PvTable を作成（ヒープ確保）
    pub fn new() -> Self {
        Self {
            table: vec![[Move::NONE; PV_SIZE]; PV_SIZE]
                .into_boxed_slice()
                .try_into()
                .unwrap_or_else(|_| unreachable!()),
            len: [0; PV_SIZE],
        }
    }

    /// 指定 ply の PV をクリア
    #[inline]
    pub fn clear(&mut self, ply: usize) {
        debug_assert!(ply < PV_SIZE);
        self.len[ply] = 0;
    }

    /// 指定 ply の PV を更新（best_move を先頭に、ply+1 の PV を続ける）
    #[inline]
    pub fn update(&mut self, ply: usize, mv: Move) {
        debug_assert!(ply + 1 < PV_SIZE);
        let child_len = self.len[ply + 1].min(PV_SIZE - 1);
        // split_at_mut で安全に別行を同時に参照（unsafe 回避）
        let (lo, hi) = self.table.split_at_mut(ply + 1);
        lo[ply][0] = mv;
        lo[ply][1..1 + child_len].copy_from_slice(&hi[0][..child_len]);
        self.len[ply] = child_len + 1;
    }

    /// 指定 ply の PV ラインを取得
    #[inline]
    pub fn line(&self, ply: usize) -> &[Move] {
        debug_assert!(ply < PV_SIZE);
        &self.table[ply][..self.len[ply]]
    }
}

// =============================================================================
// 定数
// =============================================================================

/// 探索スタックのサイズ（MAX_PLY + マージン）
pub const STACK_SIZE: usize = MAX_PLY as usize + 10;

// =============================================================================
// NodeType
// =============================================================================

/// ノードの種類
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeType {
    /// ルートノード
    Root,
    /// Principal Variationノード（最善手が期待されるノード）
    PV,
    /// 非PVノード
    NonPV,
}

impl NodeType {
    /// PVノードか（Root | PV）
    #[inline]
    pub const fn is_pv(self) -> bool {
        matches!(self, Self::Root | Self::PV)
    }
}

// =============================================================================
// ContHistKey（ContinuationHistoryキー）
// =============================================================================

/// ContinuationHistoryを参照するためのキー情報
///
/// 各ノードで指し手実行後に設定し、
/// 後続のノードでContinuationHistoryテーブルを参照する際に使用する。
#[derive(Clone, Copy, Debug)]
pub struct ContHistKey {
    /// 王手がかかっているか
    pub in_check: bool,
    /// 駒取りの手か
    pub capture: bool,
    /// 移動した駒（成り後の駒）
    pub piece: Piece,
    /// 移動先のマス
    pub to: Square,
}

impl ContHistKey {
    /// 新しいContHistKeyを作成
    pub fn new(in_check: bool, capture: bool, piece: Piece, to: Square) -> Self {
        Self {
            in_check,
            capture,
            piece,
            to,
        }
    }

    /// null move 用の sentinel キーを返す。
    ///
    /// null move ply では `Piece::NONE` + `Square::SQ_11` を
    /// sentinel として格納し、continuation history 更新時に `piece.is_none()` で
    /// スキップ判定する。
    #[inline]
    pub fn null_sentinel() -> Self {
        Self {
            in_check: false,
            capture: false,
            piece: Piece::NONE,
            to: Square::SQ_11,
        }
    }
}

// =============================================================================
// Stack（探索スタック）
// =============================================================================

/// 探索時の各ノードの状態
#[derive(Clone)]
pub struct Stack {
    /// 前回 iteration の PV ラインを追跡中か
    ///
    /// tree-changing な探索改善でのみ参照する。
    pub follow_pv: bool,

    /// ContinuationCorrectionHistoryへの参照
    ///
    /// # Safety
    ///
    /// このポインタは以下の不変条件を満たす：
    /// - 常に有効な`CorrectionPieceToHistory`テーブルを指す（`dangling()`は初期値のみ）
    /// - `SearchWorker::reset_cont_history_ptrs()`でsentinelに初期化される
    /// - 指し手実行時に`CorrectionHistory`内の対応テーブルへ更新される
    /// - 参照先を所有する`HistoryCell`は`SearchWorker`の生存期間中に再配置されない
    pub cont_correction_ptr: NonNull<CorrectionPieceToHistory>,

    /// ContinuationHistoryへの参照
    ///
    /// sentinelをセットする前提のためOptionではなく生ポインタで保持する。
    ///
    /// # Safety
    ///
    /// このポインタは以下の不変条件を満たす：
    /// - 常に有効な `PieceToHistory` テーブルを指す（`dangling()` は初期値のみ）
    /// - `SearchWorker::reset_cont_history_ptrs()` でsentinelに初期化される
    /// - `SearchWorker::set_cont_history_for_move()` で `continuation_history` 内のテーブルを指すよう更新される
    /// - 参照先は `SearchWorker::history` フィールドが所有しており、`SearchWorker` の生存期間中は有効
    pub cont_history_ptr: NonNull<PieceToHistory>,

    /// ContinuationHistoryキー
    /// do_move後に設定し、後続ノードでContinuationHistory参照に使用
    pub cont_hist_key: Option<ContHistKey>,

    /// ルートからの手数
    pub ply: i32,

    /// このノードで選択されている手
    pub current_move: Move,

    /// Singular Extension用の除外手
    pub excluded_move: Move,

    /// 評価関数の値
    pub static_eval: Value,

    /// History統計のスコア（キャッシュ）
    pub stat_score: i32,

    /// このノードで調べた手の数
    pub move_count: i32,

    /// 王手がかかっているか
    pub in_check: bool,

    /// TTエントリがPVノードからのものか
    pub tt_pv: bool,

    /// TTにヒットしたか
    pub tt_hit: bool,

    /// βカットした回数
    pub cutoff_cnt: i32,

    /// このノードでのreduction量
    pub reduction: i32,

    /// 親ノードが変わってから、この ply の兄弟ノードで null move が fail high した回数
    pub nmp_fail_high_count: i32,
}

impl Default for Stack {
    fn default() -> Self {
        Self {
            follow_pv: false,
            cont_correction_ptr: NonNull::dangling(),
            cont_history_ptr: NonNull::dangling(),
            cont_hist_key: None,
            ply: 0,
            current_move: Move::NONE,
            excluded_move: Move::NONE,
            static_eval: Value::NONE,
            stat_score: 0,
            move_count: 0,
            in_check: false,
            tt_pv: false,
            tt_hit: false,
            cutoff_cnt: 0,
            reduction: 0,
            nmp_fail_high_count: 0,
        }
    }
}

impl Stack {
    /// 新しいスタックを作成
    pub fn new() -> Self {
        Self::default()
    }

    /// plyを設定して新しいスタックを作成
    pub fn with_ply(ply: i32) -> Self {
        Self {
            ply,
            ..Self::default()
        }
    }
}

/// 探索で使用するスタック配列
pub type StackArray = [Stack; STACK_SIZE];

/// StackArrayを初期化
pub fn init_stack_array() -> StackArray {
    std::array::from_fn(|i| Stack::with_ply(i as i32))
}

// =============================================================================
// SmallMoveList（固定長の指し手リスト）
// =============================================================================

/// 固定長の指し手リスト
///
/// SEARCHEDLIST_CAPACITY（32手）をベースに設計。
/// ヒープ割り当てを避け、探索ホットパスでの性能を向上させる。
///
/// 目的は「そのノードで試した全手の保存」ではなく、
/// 「統計更新のための代表集合」の保存。
/// 例: history テーブルやkillerムーブの更新に使用する手のリスト。
/// 32手を超える場合は古い統計情報で十分と判断される。
pub struct SmallMoveList<const N: usize> {
    buf: [Move; N],
    len: usize,
}

impl<const N: usize> SmallMoveList<N> {
    /// 空のSmallMoveListを作成
    #[inline]
    pub fn new() -> Self {
        Self {
            buf: [Move::NONE; N],
            len: 0,
        }
    }

    /// 指し手を追加
    ///
    /// 容量を超えた場合は無視する（32手を超える分は記録しない）
    #[inline]
    pub fn push(&mut self, mv: Move) {
        if self.len < N {
            self.buf[self.len] = mv;
            self.len += 1;
        }
    }

    /// 現在の要素数
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// 空かどうか
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// イテレータを返す
    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = &Move> {
        // SAFETY: self.len <= N は push() で保証。buf は N 要素で初期化済み。
        unsafe { self.buf.get_unchecked(..self.len) }.iter()
    }
}

impl<const N: usize> Default for SmallMoveList<N> {
    fn default() -> Self {
        Self::new()
    }
}

/// 探索用の固定長指し手リスト
pub const SEARCHED_MOVES_CAPACITY: usize = 32;

/// quiets_tried / captures_tried 用の型エイリアス
///
/// alpha-beta探索で試行した静的手(quiets)と捕獲手(captures)を記録するための
/// 固定長リスト。統計更新（history, capture_history等）に使用される。
pub type SearchedMoveList = SmallMoveList<SEARCHED_MOVES_CAPACITY>;

// =============================================================================
// RootMove（ルート手の情報）
// =============================================================================

/// ルートでの指し手情報
pub struct RootMove {
    /// 探索スコア
    pub score: Value,
    /// 前回のスコア
    pub previous_score: Value,
    /// 平均スコア
    pub average_score: Value,
    /// 二乗平均スコア（aspiration window用）
    pub mean_squared_score: Option<i64>,
    /// スコアの下界フラグ
    pub score_lower_bound: bool,
    /// スコアの上界フラグ
    pub score_upper_bound: bool,
    /// 選択深さ（最大到達深度）
    pub sel_depth: i32,
    /// この手の探索にかかったeffort（ノード数の割合）
    pub effort: f64,
    /// PV（Principal Variation）
    /// `pv[0]`が指し手自体
    pub pv: Vec<Move>,
}

impl Clone for RootMove {
    fn clone(&self) -> Self {
        Self {
            score: self.score,
            previous_score: self.previous_score,
            average_score: self.average_score,
            mean_squared_score: self.mean_squared_score,
            score_lower_bound: self.score_lower_bound,
            score_upper_bound: self.score_upper_bound,
            sel_depth: self.sel_depth,
            effort: self.effort,
            pv: self.pv.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        // 完了iterationの退避で、各ルート手のPV容量も再利用する。
        let Self {
            score,
            previous_score,
            average_score,
            mean_squared_score,
            score_lower_bound,
            score_upper_bound,
            sel_depth,
            effort,
            pv,
        } = source;
        self.score = *score;
        self.previous_score = *previous_score;
        self.average_score = *average_score;
        self.mean_squared_score = *mean_squared_score;
        self.score_lower_bound = *score_lower_bound;
        self.score_upper_bound = *score_upper_bound;
        self.sel_depth = *sel_depth;
        self.effort = *effort;
        self.pv.clone_from(pv);
    }
}

impl RootMove {
    /// 指し手から新しいRootMoveを作成
    pub fn new(mv: Move) -> Self {
        Self {
            score: Value::new(-32001), // MINUS_INFINITE相当
            previous_score: Value::new(-32001),
            average_score: Value::new(-32001),
            mean_squared_score: None,
            score_lower_bound: false,
            score_upper_bound: false,
            sel_depth: 0,
            effort: 0.0,
            pv: vec![mv],
        }
    }

    /// 指し手を取得
    #[inline]
    pub fn mv(&self) -> Move {
        self.pv[0]
    }

    /// 最後に探索した窓に対する `score` の種類。窓の外で返った値は下界・上界になる。
    #[inline]
    pub fn score_bound(&self) -> Bound {
        if self.score_lower_bound {
            Bound::Lower
        } else if self.score_upper_bound {
            Bound::Upper
        } else {
            Bound::Exact
        }
    }

    /// PVを更新
    pub fn update_pv(&mut self, child_pv: &[Move]) {
        // pv[0]（自分自身の手）は保持し、child_pvを追加
        self.pv.truncate(1);
        self.pv.extend_from_slice(child_pv);
    }

    /// 置換表からポンダー手を抽出（TODO: TT連携時に実装）
    pub fn extract_ponder_from_tt(&mut self, _pos: &Position) -> bool {
        // Phase 6c以降で実装
        false
    }

    /// 平均スコア・二乗平均スコアを蓄積（aspiration の初期窓用）
    pub fn accumulate_score_stats(&mut self, value: Value) {
        // average_score: 初回はそのまま、2回目以降は前回と現在の平均
        self.average_score = if self.average_score.raw() == -Value::INFINITE.raw() {
            value
        } else {
            let avg = (self.average_score.raw() + value.raw()) / 2;
            Value::new(avg)
        };

        // mean_squared_score: |value| * value を平均
        let sample = (value.raw() as i64) * (value.raw().abs() as i64);
        self.mean_squared_score = Some(match self.mean_squared_score {
            Some(prev) => (prev + sample) / 2,
            None => sample,
        });
    }
}

impl PartialEq for RootMove {
    fn eq(&self, other: &Self) -> bool {
        self.pv[0] == other.pv[0]
    }
}

impl Eq for RootMove {}

/// スコアの降順でソート（score優先、同点はprevious_score）
impl PartialOrd for RootMove {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RootMove {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // 降順ソート: スコアが高い方が先
        // スコア同点時はprevious_scoreで比較
        match other.score.raw().cmp(&self.score.raw()) {
            std::cmp::Ordering::Equal => other.previous_score.raw().cmp(&self.previous_score.raw()),
            ord => ord,
        }
    }
}

// =============================================================================
// RootMoves（ルート手のリスト）
// =============================================================================

/// ルート局面での候補手リスト
pub struct RootMoves {
    moves: Vec<RootMove>,
    has_supplemental_moves: bool,
}

impl Clone for RootMoves {
    fn clone(&self) -> Self {
        Self {
            moves: self.moves.clone(),
            has_supplemental_moves: self.has_supplemental_moves,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        // 反復ごとの退避では既存バッファを再利用する。
        self.moves.clone_from(&source.moves);
        self.has_supplemental_moves = source.has_supplemental_moves;
    }
}

impl RootMoves {
    /// 空のRootMovesを作成
    pub fn new() -> Self {
        Self {
            moves: Vec::new(),
            has_supplemental_moves: false,
        }
    }

    /// テスト用: 指定されたRootMoveで初期化
    #[cfg(test)]
    pub(crate) fn from_vec(moves: Vec<RootMove>) -> Self {
        Self {
            moves,
            has_supplemental_moves: false,
        }
    }

    /// 合法手からRootMovesを初期化
    ///
    /// # Arguments
    /// * `pos` - 現在の局面
    /// * `search_moves` - 探索対象の手（空なら通常探索用の合法手）
    ///
    /// 明示された合法な不成も候補に含める。通常の候補順を保ち、
    /// 通常生成にない要求手は重複を除いて要求順で末尾へ追加する。
    pub fn from_legal_moves(pos: &Position, search_moves: &[Move]) -> Self {
        let mut legal_moves = MoveList::new();
        // パス権利が有効な場合、パス手も含める
        generate_legal_with_pass(pos, &mut legal_moves);
        let mut moves = Vec::new();

        for &mv in legal_moves.as_slice() {
            // search_movesが指定されていれば、その中にある手のみ
            if search_moves.is_empty() || search_moves.contains(&mv) {
                moves.push(RootMove::new(mv));
            }
        }

        let mut has_supplemental_moves = false;
        if search_moves.iter().any(|&mv| !legal_moves.contains(mv)) {
            // 通常探索で省く不成でも、明示要求なら全合法手に照らして補完する。
            legal_moves.set_len(0);
            generate_legal_all_with_pass(pos, &mut legal_moves);
            for &mv in search_moves {
                if legal_moves.contains(mv) && !moves.iter().any(|root| root.mv() == mv) {
                    moves.push(RootMove::new(mv));
                    has_supplemental_moves = true;
                }
            }
        }

        Self {
            moves,
            has_supplemental_moves,
        }
    }

    #[inline]
    pub(super) fn has_supplemental_moves(&self) -> bool {
        self.has_supplemental_moves
    }

    /// 手の数
    #[inline]
    pub fn len(&self) -> usize {
        self.moves.len()
    }

    /// 空かどうか
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty()
    }

    /// 全ての手をクリア
    #[inline]
    pub fn clear(&mut self) {
        self.moves.clear();
        self.has_supplemental_moves = false;
    }

    /// イテレータ
    pub fn iter(&self) -> impl Iterator<Item = &RootMove> {
        self.moves.iter()
    }

    /// 可変イテレータ
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut RootMove> {
        self.moves.iter_mut()
    }

    /// インデックスアクセス
    #[inline]
    pub fn get(&self, index: usize) -> Option<&RootMove> {
        self.moves.get(index)
    }

    /// 可変インデックスアクセス
    #[inline]
    pub fn get_mut(&mut self, index: usize) -> Option<&mut RootMove> {
        self.moves.get_mut(index)
    }

    /// 最善手を先頭に移動
    pub fn move_to_front(&mut self, idx: usize) {
        if idx > 0 && idx < self.moves.len() {
            let rm = self.moves.remove(idx);
            self.moves.insert(0, rm);
        }
    }

    /// 指定インデックスの要素を別のインデックスに移動
    ///
    /// from_idxの要素をremoveして、to_idxにinsertする。
    /// MultiPVループで使用。
    ///
    /// # Arguments
    /// * `from_idx` - 移動元インデックス
    /// * `to_idx` - 移動先インデックス
    pub fn move_to_index(&mut self, from_idx: usize, to_idx: usize) {
        if from_idx != to_idx && from_idx < self.moves.len() {
            let rm = self.moves.remove(from_idx);
            let insert_idx = to_idx.min(self.moves.len());
            self.moves.insert(insert_idx, rm);
        }
    }

    /// スコアでソート（降順）
    pub fn sort(&mut self) {
        Self::sort_slice(&mut self.moves);
    }

    /// 指定範囲をスコア降順で安定ソート
    ///
    /// 同じスコアの場合、元の順序を保持する。
    ///
    /// # Arguments
    /// * `start` - ソート開始インデックス
    /// * `end` - ソート終了インデックス（この要素は含まない）
    pub fn stable_sort_range(&mut self, start: usize, end: usize) {
        if start >= end || end > self.moves.len() {
            return;
        }

        Self::sort_slice(&mut self.moves[start..end]);
    }

    fn sort_slice(moves: &mut [RootMove]) {
        // 少数候補の順位変更は確保せず直し、移動量が線形の上限を超えれば安定sortへ戻す。
        let mut remaining_shifts = moves.len().saturating_mul(2);
        for index in 1..moves.len() {
            if !moves[index - 1].cmp(&moves[index]).is_gt() {
                continue;
            }
            // prefixは整列済み。同点候補の後ろへ挿入し、元の相対順序を保持する。
            let destination =
                moves[..index].partition_point(|root| !root.cmp(&moves[index]).is_gt());
            let shifts = index - destination;
            if shifts > remaining_shifts {
                moves.sort();
                return;
            }
            moves[destination..=index].rotate_right(1);
            remaining_shifts -= shifts;
        }
    }

    /// RootMoveを末尾に追加
    pub fn push(&mut self, rm: RootMove) {
        self.moves.push(rm);
    }

    /// 指定した手を含むか
    pub fn contains(&self, mv: Move) -> bool {
        self.moves.iter().any(|rm| rm.mv() == mv)
    }

    /// 指定した手のインデックスを取得
    pub fn find(&self, mv: Move) -> Option<usize> {
        self.moves.iter().position(|rm| rm.mv() == mv)
    }

    /// 開始インデックスを指定して手を検索
    ///
    /// start 以降から指定した手を探す。
    pub fn find_from(&self, mv: Move, start: usize) -> Option<usize> {
        self.moves[start..].iter().position(|rm| rm.mv() == mv).map(|i| i + start)
    }

    /// 内部Vecへの参照
    pub fn as_slice(&self) -> &[RootMove] {
        &self.moves
    }

    /// 内部Vecへの可変参照
    pub fn as_mut_slice(&mut self) -> &mut [RootMove] {
        &mut self.moves
    }
}

impl Default for RootMoves {
    fn default() -> Self {
        Self::new()
    }
}

impl std::ops::Index<usize> for RootMoves {
    type Output = RootMove;

    fn index(&self, index: usize) -> &Self::Output {
        &self.moves[index]
    }
}

impl std::ops::IndexMut<usize> for RootMoves {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        &mut self.moves[index]
    }
}

// =============================================================================
// TT値の変換（詰みスコア補正）
// =============================================================================

/// 探索値をTT保存用に変換（詰みスコアをply基準からroot基準に変換）
///
/// 詰みスコアは「あと何手で詰むか」を表すが、TTに保存する際は
/// ルートからの手数を補正する必要がある。
#[inline]
pub fn value_to_tt(v: Value, ply: i32) -> Value {
    if v == Value::NONE {
        Value::NONE
    } else if v.is_win() {
        Value::new(v.raw() + ply)
    } else if v.is_loss() {
        Value::new(v.raw() - ply)
    } else {
        v
    }
}

/// TT値を探索用に変換（詰みスコアをroot基準からply基準に変換）
#[inline]
pub fn value_from_tt(v: Value, ply: i32) -> Value {
    if v == Value::NONE {
        Value::NONE
    } else if v.is_win() {
        Value::new(v.raw() - ply)
    } else if v.is_loss() {
        Value::new(v.raw() + ply)
    } else {
        v
    }
}

/// 千日手/優劣局面を評価値に変換
///
/// draw_value_table は SearchContext.draw_value_table を渡す。
/// REPETITION_DRAW の場合、`drawValueTable[stm]` を返す。
#[inline]
pub fn draw_value(
    state: RepetitionState,
    stm: crate::types::Color,
    draw_value_table: &[Value; 2],
) -> Value {
    match state {
        RepetitionState::Draw => draw_value_table[stm as usize],
        RepetitionState::Win => Value::MATE,
        RepetitionState::Lose => -Value::MATE,
        // VALUE_SUPERIOR = VALUE_TB_WIN_IN_MAX_PLY - 1
        // 詰みスコアの閾値より1小さい値を使い、is_win()/is_loss()に掛からないようにする。
        // これにより value_from_tt/value_to_tt でのply補正が適用されない。
        RepetitionState::Superior => Value::new(Value::MATE_IN_MAX_PLY.raw() - 1),
        RepetitionState::Inferior => Value::new(Value::MATED_IN_MAX_PLY.raw() + 1),
        RepetitionState::None => Value::NONE,
    }
}

// =============================================================================
// テスト
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    const UNDERPROMOTIONS: [(&str, &str); 8] = [
        ("k8/9/9/4B4/9/9/9/9/4K4 b - 1", "5d4c"),
        ("k8/9/9/4R4/9/9/9/9/4K4 b - 1", "5d5c"),
        ("k8/9/9/4P4/9/9/9/9/4K4 b - 1", "5d5c"),
        ("k8/9/4L4/9/9/9/9/9/4K4 b - 1", "5c5b"),
        ("4k4/9/9/9/9/4b4/9/9/8K w - 1", "5f6g"),
        ("4k4/9/9/9/9/4r4/9/9/8K w - 1", "5f5g"),
        ("4k4/9/9/9/9/4p4/9/9/8K w - 1", "5f5g"),
        ("4k4/9/9/9/9/9/4l4/9/8K w - 1", "5g5h"),
    ];

    #[test]
    fn root_searchmoves_restores_requested_underpromotions() {
        for (sfen, usi) in UNDERPROMOTIONS {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            let mut ordinary = MoveList::new();
            generate_legal_with_pass(&pos, &mut ordinary);
            assert!(!ordinary.contains(mv), "{sfen}: {usi}");
            let roots = RootMoves::from_legal_moves(&pos, &[mv]);
            assert_eq!(roots.iter().map(RootMove::mv).collect::<Vec<_>>(), [mv]);
            assert_eq!(pos.to_sfen(), sfen);
        }
    }

    #[test]
    fn root_searchmoves_preserves_default_and_ordinary_order() {
        for sfen in std::iter::once(crate::position::SFEN_HIRATE)
            .chain(UNDERPROMOTIONS.iter().map(|&(sfen, _)| sfen))
        {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut ordinary = MoveList::new();
            generate_legal_with_pass(&pos, &mut ordinary);
            let roots = RootMoves::from_legal_moves(&pos, &[]);
            assert!(!roots.has_supplemental_moves());
            assert_eq!(roots.iter().map(RootMove::mv).collect::<Vec<_>>(), ordinary.as_slice());
            let first = ordinary.at(0);
            let last = ordinary.at(ordinary.len() - 1);
            let restricted = RootMoves::from_legal_moves(&pos, &[last, first, last]);
            assert!(!restricted.has_supplemental_moves());
            assert_eq!(restricted.iter().map(RootMove::mv).collect::<Vec<_>>(), [first, last]);
        }
    }

    #[test]
    fn root_searchmoves_appends_missing_after_ordinary_candidates() {
        let mut pos = Position::new();
        pos.set_sfen(UNDERPROMOTIONS[0].0).unwrap();
        let first_missing = pos.to_move(Move::from_usi("5d6c").unwrap()).unwrap();
        let second_missing = pos.to_move(Move::from_usi("5d4c").unwrap()).unwrap();
        let mut ordinary = MoveList::new();
        generate_legal_with_pass(&pos, &mut ordinary);
        let first = ordinary.at(0);
        let last = ordinary.at(ordinary.len() - 1);
        let roots = RootMoves::from_legal_moves(
            &pos,
            &[
                first_missing,
                last,
                first,
                second_missing,
                first_missing,
                Move::NONE,
            ],
        );
        assert_eq!(
            roots.iter().map(RootMove::mv).collect::<Vec<_>>(),
            [first, last, first_missing, second_missing]
        );
    }

    #[test]
    fn root_searchmoves_rejects_illegal_requests() {
        for (sfen, usi) in [
            ("k8/4P4/9/9/9/9/9/9/4K4 b - 1", "5b5a"),
            ("k8/4L4/9/9/9/9/9/9/4K4 b - 1", "5b5a"),
            ("4k4/9/9/9/9/9/9/4p4/8K w - 1", "5h5i"),
            ("4k4/9/9/9/9/9/9/4l4/8K w - 1", "5h5i"),
            ("k8/9/9/4B4/9/9/9/9/4K4 b - 1", "5d5c"),
            ("k3r4/9/9/9/9/9/9/4B4/4K4 b - 1", "5h4g"),
            ("k8/9/9/9/9/9/9/9/4K4 b - 1", "P*5e"),
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            assert!(RootMoves::from_legal_moves(&pos, &[mv, mv, Move::NONE, Move::WIN]).is_empty());
        }
    }

    #[test]
    fn root_searchmoves_respects_pass_rights() {
        let mut pos = Position::new();
        pos.set_hirate();
        assert!(RootMoves::from_legal_moves(&pos, &[Move::PASS]).is_empty());
        pos.enable_pass_rights(1, 1);
        let roots = RootMoves::from_legal_moves(&pos, &[Move::PASS, Move::NONE, Move::PASS]);
        assert_eq!(roots.iter().map(RootMove::mv).collect::<Vec<_>>(), [Move::PASS]);
        pos.set_sfen_with_pass_rights("k3r4/9/9/9/9/9/9/9/4K4 b - 1", 1, 1).unwrap();
        assert!(pos.in_check());
        assert!(RootMoves::from_legal_moves(&pos, &[Move::PASS]).is_empty());
    }

    #[test]
    fn root_searchmoves_supplement_survives_clone_and_resets() {
        let mut pos = Position::new();
        pos.set_sfen(UNDERPROMOTIONS[0].0).unwrap();
        let mv = pos.to_move(Move::from_usi(UNDERPROMOTIONS[0].1).unwrap()).unwrap();
        let roots = RootMoves::from_legal_moves(&pos, &[mv]);
        assert!(roots.has_supplemental_moves());
        let mut copied = roots.clone();
        assert!(copied.has_supplemental_moves());
        copied.clear();
        assert!(!copied.has_supplemental_moves());
        copied.clone_from(&roots);
        assert!(copied.has_supplemental_moves());
        copied.clone_from(&RootMoves::from_legal_moves(&pos, &[]));
        assert!(!copied.has_supplemental_moves());
        assert!(!RootMoves::from_legal_moves(&pos, &[Move::NONE]).has_supplemental_moves());
    }

    #[test]
    fn root_searchmoves_search_visits_supplemental_nonfirst_moves() {
        use crate::eval::EvalHash;
        use crate::search::{LimitsType, SearchTuneParams, SearchWorker, TimeManagement};
        use crate::tt::TranspositionTable;
        use std::sync::{Arc, atomic::AtomicBool};

        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                let mut cases: Vec<_> = UNDERPROMOTIONS
                    .iter()
                    .map(|&(sfen, usi)| (sfen, vec![format!("{usi}+"), usi.to_owned()]))
                    .collect();
                cases.push((UNDERPROMOTIONS[0].0, vec!["5d6c".to_owned(), "5d4c".to_owned()]));
                for thread_id in [0, 1] {
                    for (sfen, moves) in &cases {
                        let mut pos = Position::new();
                        pos.set_sfen(sfen).unwrap();
                        let requested: Vec<_> = moves
                            .iter()
                            .map(|usi| pos.to_move(Move::from_usi(usi).unwrap()).unwrap())
                            .collect();
                        let limits = LimitsType {
                            depth: 1,
                            search_moves: requested,
                            ..Default::default()
                        };
                        let mut worker = SearchWorker::new(
                            Arc::new(TranspositionTable::new(1)),
                            Arc::new(EvalHash::new(1)),
                            0,
                            thread_id,
                            SearchTuneParams::default(),
                        );
                        worker.prepare_search(&limits);
                        worker.state.root_depth = 1;
                        worker.state.root_moves =
                            RootMoves::from_legal_moves(&pos, &limits.search_moves);
                        assert_eq!(worker.state.root_moves.len(), 2);
                        assert!(
                            worker
                                .state
                                .root_moves
                                .iter()
                                .all(|rm| rm.mean_squared_score.is_none())
                        );
                        let mut tm = TimeManagement::new(
                            Arc::new(AtomicBool::new(false)),
                            Arc::new(AtomicBool::new(false)),
                        );
                        worker.search_root(
                            &mut pos,
                            1,
                            -Value::INFINITE,
                            Value::INFINITE,
                            &limits,
                            &mut tm,
                        );
                        assert!(!worker.state.abort);
                        for rm in worker.state.root_moves.iter() {
                            assert!(
                                rm.mean_squared_score.is_some(),
                                "{sfen}: {} thread {thread_id}",
                                rm.mv().to_usi()
                            );
                        }
                        assert_eq!(pos.to_sfen(), *sfen);
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn root_searchmoves_search_reaches_requested_underpromotions() {
        let _guard = crate::eval::material::test_support::lock_material();
        crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
        std::thread::Builder::new()
            .stack_size(64 * 1024 * 1024)
            .spawn(|| {
                for (sfen, usi) in UNDERPROMOTIONS {
                    let mut pos = Position::new();
                    pos.set_sfen(sfen).unwrap();
                    let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
                    let mut search = crate::search::Search::new_with_eval_hash(1, 1);
                    let limits = crate::search::LimitsType {
                        depth: 1,
                        search_moves: vec![mv],
                        ..Default::default()
                    };
                    let result =
                        search.go(&mut pos, limits, None::<fn(&crate::search::SearchInfo)>);
                    assert_eq!(result.best_move, mv, "{sfen}: {usi}");
                    assert_eq!(result.pv.first(), Some(&mv));
                    assert!(result.nodes > 0);
                    assert_eq!(pos.to_sfen(), sfen);
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn test_node_type_is_pv() {
        assert!(NodeType::Root.is_pv());
        assert!(NodeType::PV.is_pv());
        assert!(!NodeType::NonPV.is_pv());
    }

    #[test]
    fn test_stack_default() {
        let stack = Stack::default();
        assert_eq!(stack.ply, 0);
        assert!(stack.current_move.is_none());
        assert!(!stack.in_check);
    }

    #[test]
    fn test_pv_table_update() {
        let mut pv = PvTable::new();
        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("3c3d").unwrap();
        let mv3 = Move::from_usi("2g2f").unwrap();

        // ply=2 に [mv3] をセット
        pv.clear(2);
        pv.clear(3);
        pv.update(2, mv3);
        assert_eq!(pv.line(2), &[mv3]);

        // ply=1 に [mv2, mv3] をセット
        pv.update(1, mv2);
        assert_eq!(pv.line(1), &[mv2, mv3]);

        // ply=0 に [mv1, mv2, mv3] をセット
        pv.update(0, mv1);
        assert_eq!(pv.line(0).len(), 3);
        assert_eq!(pv.line(0)[0], mv1);
        assert_eq!(pv.line(0)[1], mv2);
        assert_eq!(pv.line(0)[2], mv3);
    }

    #[test]
    fn test_pv_table_clear_then_reupdate() {
        let mut pv = PvTable::new();
        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("3c3d").unwrap();

        // セット → クリア → 再セットで古い len が残らないこと
        pv.clear(1);
        pv.update(0, mv1);
        assert_eq!(pv.line(0), &[mv1]);

        pv.clear(0);
        assert_eq!(pv.line(0).len(), 0);

        pv.clear(1);
        pv.update(1, mv2);
        pv.update(0, mv1);
        assert_eq!(pv.line(0), &[mv1, mv2]);
    }

    #[test]
    fn test_pv_table_max_ply_boundary() {
        use crate::types::MAX_PLY;
        let mut pv = PvTable::new();
        let mv = Move::from_usi("7g7f").unwrap();

        // ply = MAX_PLY - 1 での update（最大値付近）
        let max_ply = MAX_PLY as usize;
        pv.clear(max_ply);
        pv.update(max_ply - 1, mv);
        assert_eq!(pv.line(max_ply - 1), &[mv]);
    }

    #[test]
    fn test_root_move_new() {
        let mv = Move::from_usi("7g7f").unwrap();
        let rm = RootMove::new(mv);

        assert_eq!(rm.mv(), mv);
        assert_eq!(rm.pv.len(), 1);
        assert!(rm.score.raw() < 0);
    }

    #[test]
    fn root_moves_snapshot_reuses_pv_and_copies_metadata() {
        let mv = Move::from_usi("7g7f").unwrap();
        let reply = Move::from_usi("3c3d").unwrap();
        let mut source = RootMoves::from_vec(vec![RootMove::new(mv)]);
        let mut target = source.clone();
        target.moves[0].pv.reserve(32);
        let capacity = target.moves[0].pv.capacity();
        let pointer = target.moves[0].pv.as_ptr();
        let rm = &mut source.moves[0];
        rm.score = Value::new(123);
        rm.previous_score = Value::new(-42);
        rm.average_score = Value::new(17);
        rm.mean_squared_score = Some(-12345);
        rm.score_lower_bound = true;
        rm.score_upper_bound = true;
        rm.sel_depth = 31;
        rm.effort = 0.75;
        rm.pv.push(reply);

        for length in [2, 1] {
            source.moves[0].pv.truncate(length);
            target.clone_from(&source);
            let actual = &target.moves[0];
            let expected = &source.moves[0];
            assert_eq!(actual.pv.as_ptr(), pointer);
            assert_eq!(actual.pv.capacity(), capacity);
            assert_eq!(actual.pv, expected.pv);
            assert_eq!(actual.score, expected.score);
            assert_eq!(actual.previous_score, expected.previous_score);
            assert_eq!(actual.average_score, expected.average_score);
            assert_eq!(actual.mean_squared_score, expected.mean_squared_score);
            assert_eq!(actual.score_lower_bound, expected.score_lower_bound);
            assert_eq!(actual.score_upper_bound, expected.score_upper_bound);
            assert_eq!(actual.sel_depth, expected.sel_depth);
            assert_eq!(actual.effort, expected.effort);
        }
        source.moves[0].pv[0] = reply;
        assert_eq!(target.moves[0].pv, vec![mv]);
    }

    #[test]
    fn test_root_move_ordering() {
        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("2g2f").unwrap();

        let mut rm1 = RootMove::new(mv1);
        let mut rm2 = RootMove::new(mv2);

        rm1.score = Value::new(100);
        rm2.score = Value::new(50);

        // 降順ソート: 高スコア（rm1）が先 = 高スコアが「小さい」
        // rm1(100) vs rm2(50): rm1 が先に来るので rm1 < rm2
        assert!(rm1 < rm2, "高スコアが先（小さい）になるべき");

        // スコア同点時はprevious_scoreでも比較
        rm1.score = Value::new(100);
        rm2.score = Value::new(100);
        rm1.previous_score = Value::new(80);
        rm2.previous_score = Value::new(90);

        // スコア同点時はprevious_scoreで比較（rm2の方が大きいので降順ソートでrm2が先）
        assert_eq!(
            rm1.cmp(&rm2),
            std::cmp::Ordering::Greater,
            "previous_score: 80 < 90 なので、降順ソートでrm2が先"
        );

        // スコアもprevious_scoreも同じ場合はEqual
        rm1.previous_score = Value::new(90);
        assert_eq!(
            rm1.cmp(&rm2),
            std::cmp::Ordering::Equal,
            "スコアもprevious_scoreも同じ場合はEqual"
        );
    }

    #[test]
    fn test_root_moves_basic() {
        let mut rm = RootMoves::new();
        assert!(rm.is_empty());

        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("2g2f").unwrap();

        rm.moves.push(RootMove::new(mv1));
        rm.moves.push(RootMove::new(mv2));

        assert_eq!(rm.len(), 2);
        assert!(rm.contains(mv1));
        assert!(rm.contains(mv2));
        assert_eq!(rm.find(mv1), Some(0));
        assert_eq!(rm.find(mv2), Some(1));
    }

    #[test]
    fn test_root_moves_move_to_front() {
        let mut rm = RootMoves::new();
        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("2g2f").unwrap();
        let mv3 = Move::from_usi("3g3f").unwrap();

        rm.moves.push(RootMove::new(mv1));
        rm.moves.push(RootMove::new(mv2));
        rm.moves.push(RootMove::new(mv3));

        rm.move_to_front(2);

        assert_eq!(rm[0].mv(), mv3);
        assert_eq!(rm[1].mv(), mv1);
        assert_eq!(rm[2].mv(), mv2);
    }

    #[test]
    fn test_value_to_tt_from_tt_roundtrip() {
        // 通常値
        let v = Value::new(100);
        let ply = 5;
        assert_eq!(value_from_tt(value_to_tt(v, ply), ply), v);

        // 勝ちスコア
        let win = Value::mate_in(10);
        let converted = value_to_tt(win, ply);
        let restored = value_from_tt(converted, ply);
        assert_eq!(restored.raw(), win.raw());

        // 負けスコア
        let loss = Value::mated_in(10);
        let converted = value_to_tt(loss, ply);
        let restored = value_from_tt(converted, ply);
        assert_eq!(restored.raw(), loss.raw());

        // 無効値はそのまま保持される
        assert_eq!(value_to_tt(Value::NONE, ply), Value::NONE);
        assert_eq!(value_from_tt(Value::NONE, ply), Value::NONE);
    }

    #[test]
    fn test_draw_value_draw_uses_table_by_side_to_move() {
        let table = [Value::new(-1), Value::new(1)];
        assert_eq!(
            draw_value(RepetitionState::Draw, crate::types::Color::Black, &table),
            Value::new(-1)
        );
        assert_eq!(
            draw_value(RepetitionState::Draw, crate::types::Color::White, &table),
            Value::new(1)
        );
    }

    #[test]
    fn test_draw_value_non_draw_states_are_not_table_dependent() {
        let table = [Value::new(-123), Value::new(456)];

        assert_eq!(
            draw_value(RepetitionState::Win, crate::types::Color::Black, &table),
            Value::MATE
        );
        assert_eq!(
            draw_value(RepetitionState::Lose, crate::types::Color::White, &table),
            -Value::MATE
        );
        assert_eq!(
            draw_value(RepetitionState::Superior, crate::types::Color::Black, &table),
            Value::new(Value::MATE_IN_MAX_PLY.raw() - 1)
        );
        assert_eq!(
            draw_value(RepetitionState::Inferior, crate::types::Color::White, &table),
            Value::new(Value::MATED_IN_MAX_PLY.raw() + 1)
        );
        assert_eq!(
            draw_value(RepetitionState::None, crate::types::Color::Black, &table),
            Value::NONE
        );
    }

    #[test]
    fn test_init_stack_array() {
        let stack = init_stack_array();
        assert_eq!(stack.len(), STACK_SIZE);

        for (i, s) in stack.iter().enumerate() {
            assert_eq!(s.ply, i as i32);
        }
    }

    #[test]
    fn test_root_move_accumulate_score_stats() {
        let mv = Move::from_usi("7g7f").unwrap();
        let mut rm = RootMove::new(mv);

        // 初回はそのまま反映
        rm.accumulate_score_stats(Value::new(100));
        assert_eq!(rm.average_score.raw(), 100);
        assert_eq!(rm.mean_squared_score, Some(10_000));

        // 2回目以降は平均を取る
        rm.accumulate_score_stats(Value::new(-60));
        assert_eq!(rm.average_score.raw(), 20); // (100 + -60) / 2
        // mean_squared_score は value * |value| を平均するため符号を保持する
        assert_eq!(rm.mean_squared_score, Some((10_000 - 3_600) / 2));
    }

    #[test]
    fn test_small_move_list_basic() {
        let mut list: SmallMoveList<4> = SmallMoveList::new();
        assert!(list.is_empty());
        assert_eq!(list.len(), 0);

        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("2g2f").unwrap();

        list.push(mv1);
        assert_eq!(list.len(), 1);
        assert!(!list.is_empty());

        list.push(mv2);
        assert_eq!(list.len(), 2);

        let moves: Vec<_> = list.iter().copied().collect();
        assert_eq!(moves, vec![mv1, mv2]);
    }

    #[test]
    fn test_small_move_list_capacity_limit() {
        let mut list: SmallMoveList<2> = SmallMoveList::new();

        let mv1 = Move::from_usi("7g7f").unwrap();
        let mv2 = Move::from_usi("2g2f").unwrap();
        let mv3 = Move::from_usi("3g3f").unwrap();

        list.push(mv1);
        list.push(mv2);
        assert_eq!(list.len(), 2);

        // 容量を超えても追加は無視される
        list.push(mv3);
        assert_eq!(list.len(), 2);

        let moves: Vec<_> = list.iter().copied().collect();
        assert_eq!(moves, vec![mv1, mv2]);
    }

    #[test]
    fn test_searched_move_list() {
        let mut list = SearchedMoveList::new();
        assert_eq!(list.len(), 0);

        // SEARCHED_MOVES_CAPACITYまで追加可能
        for i in 0..SEARCHED_MOVES_CAPACITY {
            let mv = Move::from_usi("7g7f").unwrap();
            list.push(mv);
            assert_eq!(list.len(), i + 1);
        }

        // 容量を超えると無視される
        let mv = Move::from_usi("2g2f").unwrap();
        list.push(mv);
        assert_eq!(list.len(), SEARCHED_MOVES_CAPACITY);
    }
}
