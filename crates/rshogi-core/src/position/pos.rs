//! 局面（Position）

use super::board_effect::{
    BoardEffects, LongEffects, compute_board_effects_and_long_effects, rewind_by_capturing_piece,
    rewind_by_dropping_piece, rewind_by_no_capturing_piece, update_by_capturing_piece,
    update_by_dropping_piece, update_by_no_capturing_piece,
};
use super::state::{
    CS_IDX_BISHOP, CS_IDX_DRAGON, CS_IDX_GOLD, CS_IDX_HORSE, CS_IDX_KNIGHT, CS_IDX_LANCE,
    CS_IDX_PAWN, CS_IDX_ROOK, CS_IDX_SILVER, StateInfo, check_sq_index,
};
use super::zobrist::{zobrist_hand, zobrist_pass_rights, zobrist_psq, zobrist_side};
use crate::bitboard::{
    BISHOP_STEP, Bitboard, GOLD_EFFECT, KNIGHT_EFFECT, PAWN_EFFECT, RANK_BB, ROOK_STEP,
    SILVER_EFFECT, SQUARE_BB, bishop_effect, gold_effect, king_effect, knight_effect,
    lance_step_effect, pawn_effect, rook_effect, silver_effect,
};
#[cfg(feature = "halfkx-arch")]
use crate::eval::material::material_needs_board_effects;
use crate::eval::material::{hand_piece_value, signed_piece_value};
use crate::nnue::piece_list::PieceList;
use crate::nnue::{ChangedBonaPiece, DirtyPiece, ExtBonaPiece};
use crate::prefetch::{NoPrefetch, TtPrefetch};
use crate::types::{
    Color, EnteringKingRule, File, Hand, Move, Piece, PieceType, PieceTypeSet, Rank,
    RepetitionState, Square, Value,
};

#[derive(Clone, Copy)]
struct StepAttacks {
    pawn: Bitboard,
    knight: Bitboard,
    silver: Bitboard,
    gold: Bitboard,
}

static STEP_ATTACKS: [[StepAttacks; Square::NUM]; Color::NUM] = {
    const EMPTY: StepAttacks = StepAttacks {
        pawn: Bitboard::EMPTY,
        knight: Bitboard::EMPTY,
        silver: Bitboard::EMPTY,
        gold: Bitboard::EMPTY,
    };
    let mut table = [[EMPTY; Square::NUM]; Color::NUM];
    let mut color = 0;
    while color < Color::NUM {
        let mut square = 0;
        while square < Square::NUM {
            table[color][square] = StepAttacks {
                pawn: PAWN_EFFECT[color][square],
                knight: KNIGHT_EFFECT[color][square],
                silver: SILVER_EFFECT[color][square],
                gold: GOLD_EFFECT[color][square],
            };
            square += 1;
        }
        color += 1;
    }
    table
};

/// 小駒（香・桂・銀・金とその成り駒）かどうか
#[inline]
pub(super) fn is_minor_piece(pc: Piece) -> bool {
    matches!(
        pc.piece_type(),
        PieceType::Lance
            | PieceType::Knight
            | PieceType::Silver
            | PieceType::Gold
            | PieceType::ProPawn
            | PieceType::ProLance
            | PieceType::ProKnight
            | PieceType::ProSilver
    )
}

/// 各合成Bitboardに属する駒種では全ビット1、それ以外では0となるマスク。
#[derive(Clone, Copy)]
struct CompositeMasks {
    golds: Bitboard,
    bishop_horse: Bitboard,
    rook_dragon: Bitboard,
    hdk: Bitboard,
}

static COMPOSITE_MASKS: [CompositeMasks; 16] = {
    const ZERO: CompositeMasks = CompositeMasks {
        golds: Bitboard::EMPTY,
        bishop_horse: Bitboard::EMPTY,
        rook_dragon: Bitboard::EMPTY,
        hdk: Bitboard::EMPTY,
    };
    const ONES: Bitboard = Bitboard::new(u64::MAX, u64::MAX);
    let mut masks = [ZERO; 16];
    let mut i = 1;
    while i <= PieceType::NUM {
        if let Some(pt) = PieceType::from_u8(i as u8) {
            if Position::is_gold_like(pt) {
                masks[i].golds = ONES;
            } else if Position::is_bishop_like(pt) {
                masks[i].bishop_horse = ONES;
            } else if Position::is_rook_like(pt) {
                masks[i].rook_dragon = ONES;
            }
            if Position::is_hdk(pt) {
                masks[i].hdk = ONES;
            }
        }
        i += 1;
    }
    masks
};

/// 4 手以上前に `board_key` が一致し得る局面があるか。偽なら一致する局面は無い。
#[inline]
fn may_match_repetition_tags(tags: u64, board_key: u64) -> bool {
    const LOW_BITS: u64 = 0x0101_0101_0101_0101;
    // 最下位バイトは、反復の対象にならない 2 手前の局面。
    const HIGH_BITS: u64 = 0x8080_8080_8080_8000;
    // 一致するバイトは 0 になる。桁借りで余計に真になることはあるが、0 のバイトは見逃さない。
    let diff = tags ^ (LOW_BITS * (board_key >> 56));
    diff.wrapping_sub(LOW_BITS) & !diff & HIGH_BITS != 0
}

/// 将棋の局面
#[derive(Clone)]
pub struct Position {
    // === 盤面 ===
    /// 各マスの駒 [Square]
    pub(super) board: [Piece; Square::NUM],
    /// 駒種別Bitboard [PieceType]
    pub(super) by_type: [Bitboard; PieceType::NUM + 1],
    /// 先後別Bitboard
    pub(super) by_color: [Bitboard; Color::NUM],

    // === 盤面効果 ===
    /// 各升の利き数 [Color][Square]
    board_effects: BoardEffects,
    /// 長い利きの方向（盤面効果の差分更新用）
    long_effects: LongEffects,
    /// board_effectsが最新かどうか（手動配置時の整合性維持用）
    board_effects_dirty: bool,
    board_effects_paused: bool,

    // === 合成Bitboard（attackers_to_occ最適化用）===
    /// 金相当の駒（Gold | ProPawn | ProLance | ProKnight | ProSilver）
    golds_bb: Bitboard,
    /// 角・馬（Bishop | Horse）
    bishop_horse_bb: Bitboard,
    /// 飛・龍（Rook | Dragon）
    rook_dragon_bb: Bitboard,
    /// Horse | Dragon | King（SILVER_HDK / GOLDS_HDK 計算用）
    hdk_bb: Bitboard,

    // === 手駒 ===
    /// 手駒 [Color]
    pub(super) hand: [Hand; Color::NUM],

    // === 状態 ===
    /// 状態スタック
    pub(super) state_stack: Vec<StateInfo>,
    /// 現在の状態インデックス
    state_idx: usize,
    #[cfg(debug_assertions)]
    short_mate_depth: usize,
    /// 初期局面からの手数。読み込みで受け付けるのは 0..=[`super::MAX_GAME_PLY`] で、
    /// 指し手の実行・巻き戻しで 1 ずつ増減する (負にはならない)。
    pub(super) game_ply: i32,
    /// 手番
    pub(super) side_to_move: Color,
    /// 玉の位置 [Color]
    pub(super) king_square: [Square; Color::NUM],
    /// パス権ルールが有効かどうか
    pass_rights_enabled: bool,

    // === PieceList (NNUE 高速化) ===
    /// 全40駒の BonaPiece 管理テーブル
    pub(super) piece_list: PieceList,
}

/// 入玉宣言の点数計算に必要な局面メタデータ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnteringKingPointInfo {
    /// CSA 27点法と同じ駒点。敵陣三段内の自駒と持ち駒を数え、玉は除外する。
    pub points: u32,
    /// 自玉が敵陣三段内にいるか。
    pub king_in_enemy: bool,
    /// 敵陣三段内にある自駒の枚数。玉は除外する。
    pub enemy_zone_pieces: u32,
}

impl Position {
    /// 部分ハッシュを更新（XOR）
    #[inline]
    fn xor_partial_keys(st: &mut StateInfo, pc: Piece, sq: Square) {
        if pc.piece_type() == PieceType::Pawn {
            st.pawn_key ^= zobrist_psq(pc, sq);
        } else {
            if is_minor_piece(pc) {
                st.minor_piece_key ^= zobrist_psq(pc, sq);
            }
            st.non_pawn_key[pc.color().index()] ^= zobrist_psq(pc, sq);
        }
    }

    #[inline]
    fn cur_state(&self) -> &StateInfo {
        debug_assert!(self.state_idx < self.state_stack.len());
        // SAFETY: state_idx は push_state で設定され、常に state_stack.len() 未満。
        //         state_stack は push_state で伸長するのみで縮小されず、undo 系は
        //         state_idx を戻すだけなので不変条件が維持される。
        unsafe { self.state_stack.get_unchecked(self.state_idx) }
    }

    #[inline]
    fn cur_state_mut(&mut self) -> &mut StateInfo {
        debug_assert!(self.state_idx < self.state_stack.len());
        // SAFETY: state_idx は push_state で設定され、常に state_stack.len() 未満。
        unsafe { self.state_stack.get_unchecked_mut(self.state_idx) }
    }

    /// 状態スタックに新しい StateInfo を積む（必要なら再利用）
    #[inline]
    fn push_state(&mut self, mut st: StateInfo) {
        let next_idx = self.state_idx + 1;
        st.previous = self.state_idx;
        st.repetition_tags = self.next_repetition_tags();
        if self.state_stack.len() > next_idx {
            // SAFETY: 上の条件で next_idx < state_stack.len() を保証済み。
            unsafe { *self.state_stack.get_unchecked_mut(next_idx) = st };
        } else {
            self.state_stack.push(st);
        }
        self.state_idx = next_idx;
    }

    /// 次に積む状態の `repetition_tags` を求める。
    #[inline]
    fn next_repetition_tags(&self) -> u64 {
        // 次の状態の 2 手前は、現在の状態の 1 手前。
        let Some(idx) = self.state_idx.checked_sub(1) else {
            return 0;
        };
        // SAFETY: idx < state_idx < state_stack.len()。
        let st = unsafe { self.state_stack.get_unchecked(idx) };
        (st.repetition_tags << 8) | (st.board_key >> 56)
    }

    /// 現局面から引き継ぐフィールドだけを次のStateInfoへ直接コピーし、現在位置を進める。
    ///
    /// 通常手では残りのフィールドをdo_move()内で必ず上書きする。
    /// ローカルStateInfoを完成させてからstack slotへ丸ごとmoveする二重コピーを避ける。
    #[inline]
    fn push_partial_state_in_place(&mut self) {
        let previous_idx = self.state_idx;
        let next_idx = previous_idx + 1;
        let repetition_tags = self.next_repetition_tags();
        if self.state_stack.len() <= next_idx {
            self.state_stack.push(StateInfo::new());
        }

        // SAFETY: next_idx == previous_idx + 1かつlen > next_idxなので、
        // split_at_mut後のpreviousとnextは別要素であり、両方とも範囲内。
        let (previous_states, next_states) = self.state_stack.split_at_mut(next_idx);
        let previous = unsafe { previous_states.get_unchecked(previous_idx) };
        let next = unsafe { next_states.get_unchecked_mut(0) };

        // StateInfoの全フィールドを網羅し、追加時にコピー/再構築の分類漏れを
        // コンパイルエラーとして検出する。`_`のフィールドはdo_move内で再構築する。
        let &StateInfo {
            pawn_key,
            minor_piece_key,
            non_pawn_key,
            plies_from_null,
            quiet_ply,
            continuous_check,
            pass_rights,
            board_key,
            hand_key,
            hand_snapshot: _,
            previous: _,
            checkers: _,
            blockers_for_king: _,
            pinners: _,
            check_squares: _,
            captured_piece: _,
            repetition_tags: _,
            repetition: _,
            repetition_times: _,
            repetition_type: _,
            material_value,
            last_move: _,
        } = previous;

        next.pawn_key = pawn_key;
        next.minor_piece_key = minor_piece_key;
        next.non_pawn_key = non_pawn_key;
        next.plies_from_null = plies_from_null;
        next.quiet_ply = quiet_ply;
        next.continuous_check = continuous_check;
        next.pass_rights = pass_rights;
        next.board_key = board_key;
        next.hand_key = hand_key;
        next.material_value = material_value;
        next.previous = previous_idx;
        next.repetition_tags = repetition_tags;

        self.state_idx = next_idx;
    }

    // ========== 局面設定 ==========

    /// 空の局面を生成
    pub fn new() -> Self {
        Self::with_state_stack(vec![StateInfo::new()])
    }

    /// 空の局面を、状態スタックの領域 `state_stack` (要素は 1 つの初期状態) を使って作る
    pub(super) fn with_state_stack(state_stack: Vec<StateInfo>) -> Self {
        debug_assert_eq!(state_stack.len(), 1);
        Position {
            board: [Piece::NONE; Square::NUM],
            by_type: [Bitboard::EMPTY; PieceType::NUM + 1],
            by_color: [Bitboard::EMPTY; Color::NUM],
            board_effects: BoardEffects::new(),
            long_effects: LongEffects::new(),
            board_effects_dirty: false,
            board_effects_paused: false,
            golds_bb: Bitboard::EMPTY,
            bishop_horse_bb: Bitboard::EMPTY,
            rook_dragon_bb: Bitboard::EMPTY,
            hdk_bb: Bitboard::EMPTY,
            hand: [Hand::EMPTY; Color::NUM],
            state_stack,
            state_idx: 0,
            #[cfg(debug_assertions)]
            short_mate_depth: 0,
            game_ply: 0,
            side_to_move: Color::Black,
            king_square: [Square::SQ_11; Color::NUM],
            pass_rights_enabled: false,
            piece_list: PieceList::new(),
        }
    }

    // ========== 盤面アクセス ==========

    /// 指定マスの駒を取得
    #[inline]
    pub fn piece_on(&self, sq: Square) -> Piece {
        self.board[sq]
    }

    /// 直前の手で取られた駒を返す
    ///
    /// pos.captured_piece()
    #[inline]
    pub fn captured_piece(&self) -> Piece {
        self.cur_state().captured_piece
    }

    /// 全駒のBitboard（占有）
    #[inline]
    pub fn occupied(&self) -> Bitboard {
        self.by_color[Color::Black] | self.by_color[Color::White]
    }

    /// 指定駒種のBitboard
    #[inline]
    pub fn pieces_pt(&self, pt: PieceType) -> Bitboard {
        debug_assert!((pt as usize) < self.by_type.len());
        // SAFETY: PieceType は 0..=14、by_type の長さは PieceType::NUM+1=15。
        unsafe { *self.by_type.get_unchecked(pt as usize) }
    }

    /// 指定手番の駒のBitboard
    #[inline]
    pub fn pieces_c(&self, c: Color) -> Bitboard {
        self.by_color[c]
    }

    /// 指定手番・駒種のBitboard
    #[inline]
    pub fn pieces(&self, c: Color, pt: PieceType) -> Bitboard {
        debug_assert!((pt as usize) < self.by_type.len());
        // SAFETY: PieceType は 0..=14、by_type の長さは PieceType::NUM+1=15。
        self.by_color[c] & unsafe { *self.by_type.get_unchecked(pt as usize) }
    }

    /// 駒種集合のBitboard（先後無視）
    #[inline]
    pub fn pieces_by_types(&self, set: PieceTypeSet) -> Bitboard {
        if set.is_empty() {
            return Bitboard::EMPTY;
        }
        if set.is_all() {
            return self.occupied();
        }

        let mut bb = Bitboard::EMPTY;
        for pt in set.iter() {
            bb |= self.by_type[pt as usize];
        }
        bb
    }

    /// 駒種集合のBitboard（手番指定）
    #[inline]
    pub fn pieces_c_by_types(&self, c: Color, set: PieceTypeSet) -> Bitboard {
        if set.is_empty() {
            return Bitboard::EMPTY;
        }
        if set.is_all() {
            return self.by_color[c.index()];
        }

        let mut bb = Bitboard::EMPTY;
        for pt in set.iter() {
            bb |= self.by_type[pt as usize] & self.by_color[c.index()];
        }
        bb
    }

    // ========== 合成Bitboardアクセサ ==========

    /// 駒種が金相当（金、と、成香、成桂、成銀）かどうか
    #[inline]
    const fn is_gold_like(pt: PieceType) -> bool {
        matches!(
            pt,
            PieceType::Gold
                | PieceType::ProPawn
                | PieceType::ProLance
                | PieceType::ProKnight
                | PieceType::ProSilver
        )
    }

    /// 駒種が角・馬かどうか
    #[inline]
    const fn is_bishop_like(pt: PieceType) -> bool {
        matches!(pt, PieceType::Bishop | PieceType::Horse)
    }

    /// 駒種が飛・龍かどうか
    #[inline]
    const fn is_rook_like(pt: PieceType) -> bool {
        matches!(pt, PieceType::Rook | PieceType::Dragon)
    }

    /// 駒種が馬・龍・玉かどうか（HDK合成Bitboard用）
    #[inline]
    const fn is_hdk(pt: PieceType) -> bool {
        matches!(pt, PieceType::Horse | PieceType::Dragon | PieceType::King)
    }

    /// 金相当の駒のBitboard（先後両方）
    #[inline]
    pub fn golds(&self) -> Bitboard {
        self.golds_bb
    }

    /// 金相当の駒のBitboard（手番指定）
    #[inline]
    pub fn golds_c(&self, c: Color) -> Bitboard {
        self.golds_bb & self.by_color[c.index()]
    }

    /// 角・馬のBitboard
    #[inline]
    pub fn bishop_horse(&self) -> Bitboard {
        self.bishop_horse_bb
    }

    /// 飛・龍のBitboard
    #[inline]
    pub fn rook_dragon(&self) -> Bitboard {
        self.rook_dragon_bb
    }

    /// 手駒を取得
    #[inline]
    pub fn hand(&self, c: Color) -> Hand {
        self.hand[c.index()]
    }

    /// 玉の位置を取得
    #[inline]
    pub fn king_square(&self, c: Color) -> Square {
        self.king_square[c.index()]
    }

    /// 評価や通常の着手に入る前に、詰み専用の着手がすべて戻っていることを確認する。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_assert_no_short_mate_moves(&self) {
        debug_assert_eq!(self.short_mate_depth, 0, "short-mate moves have not been undone");
    }

    /// PieceList への参照を取得
    #[inline]
    pub fn piece_list(&self) -> &PieceList {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        &self.piece_list
    }

    /// 手番を取得
    #[inline]
    pub fn side_to_move(&self) -> Color {
        self.side_to_move
    }

    /// TT等に保存された16bit指し手を安全に取り出す
    /// - 無効な符号化や手番不一致の手はNone
    /// - 合法性までは保証しないが、明らかに不整合な手を弾く
    /// - 通常手は駒情報（moved_piece_after）を上位16bitに付加して返す
    /// - PASSは盤面やパス権に依存せず保持する。可否は can_pass() で別途判定する
    /// - WINは着手ではなく宣言勝ちの結果なのでNone。declaration_win() で判定する
    pub fn to_move(&self, mv: Move) -> Option<Move> {
        // 下位16bitの符号化を先に検証する。
        // TT競合で壊れた move16 をここで弾き、probe() 側でcontinueできるようにする。
        let mv = Move::from_u16_checked(mv.raw())?;

        if mv.is_pass() {
            return Some(Move::PASS);
        }
        if mv.is_win() {
            return None;
        }

        if mv.is_none() {
            return Some(Move::NONE);
        }

        if mv.is_drop() {
            // 打ち駒の持ち駒有無はチェックしない。
            // TT衝突で別局面のmoveが入っている場合でも、move自体は返す。
            // 探索時のlegality checkで弾かれるため問題ない。
            let pt = mv.drop_piece_type();
            let dropped_pc = Piece::make(self.side_to_move, pt);
            Some(mv.with_piece(dropped_pc))
        } else {
            let from = mv.from();
            let pc = self.piece_on(from);
            if pc.is_some() && pc.color() == self.side_to_move {
                // 成りフラグが立っている場合、その駒種が成れるかをチェック
                // ハッシュ衝突等で不正な成りフラグを持つ指し手を弾く
                if mv.is_promote() && !pc.piece_type().can_promote() {
                    return None;
                }
                // 駒情報を付加
                let moved_pc = if mv.is_promote() {
                    // 229-231行目でcan_promote()を検証済みのため安全
                    pc.promote().expect("already validated can_promote")
                } else {
                    pc
                };
                Some(mv.with_piece(moved_pc))
            } else {
                None
            }
        }
    }

    /// 手数を取得
    #[inline]
    pub fn game_ply(&self) -> i32 {
        self.game_ply
    }

    /// 千日手/優劣局面判定（do_move 時に計算した情報を使用）
    ///
    /// `rep < ply` で判定する（`rep.abs() < ply` ではない）。
    /// - `rep > 0`: 4回目に達していない反復、または持駒の優劣局面。値は比較先までの手数。
    ///   `rep < ply` で比較先が探索ルート以前にある場合を除外する。
    /// - `rep < 0`: 同一局面が4回目以降となる確定反復。通常のDrawも連続王手のWin/Loseも含む。
    ///   `ply >= 0` ならルートとの距離によらず検出する。`rep.abs()` で比較すると確定反復を見逃す。
    pub fn repetition_state(&self, ply: i32) -> RepetitionState {
        let rep = self.cur_state().repetition;
        if rep != 0 && rep < ply {
            return self.cur_state().repetition_type;
        }

        RepetitionState::None
    }

    /// 現在の状態を取得
    #[inline]
    pub fn state(&self) -> &StateInfo {
        self.cur_state()
    }

    /// 直前の局面の状態（StateInfo）を取得
    pub fn previous_state(&self) -> Option<&StateInfo> {
        self.cur_state().previous_index().map(|idx| &self.state_stack[idx])
    }

    /// 任意のインデックスのStateInfoを取得（NNUE祖先探索用）
    #[inline]
    pub fn state_at(&self, idx: usize) -> &StateInfo {
        &self.state_stack[idx]
    }

    /// 現在のstate_indexを取得（NNUE祖先探索用）
    #[inline]
    pub fn state_index(&self) -> usize {
        self.state_idx
    }

    /// 現局面から指定手数先までの履歴領域を予約する。容量を確保できなければエラーを返す。
    pub fn try_reserve_move_history(
        &mut self,
        additional_plies: usize,
    ) -> Result<(), std::collections::TryReserveError> {
        let required = self.state_idx.saturating_add(1).saturating_add(additional_plies);
        self.state_stack.try_reserve(required.saturating_sub(self.state_stack.len()))
    }

    /// 現在の状態を可変で取得（NNUE差分更新など内部状態の更新用）
    #[inline]
    pub fn state_mut(&mut self) -> &mut StateInfo {
        self.cur_state_mut()
    }

    /// 局面のハッシュキー
    #[inline]
    pub fn key(&self) -> u64 {
        self.cur_state().key()
    }

    /// PASS 以外の合法手を指した後の [`Position::key`] を、局面を変更せずに計算する。
    ///
    /// `do_move` で局面を進める (利きや評価関数の差分も更新する) より軽いので、多くの手の行き先を
    /// ハッシュで引くときに使う。PASS と非合法手を渡してはならない (panic し得る)。
    #[inline]
    pub fn key_after(&self, m: Move) -> u64 {
        let (board_key, hand_key) = self.keys_after(m);
        board_key ^ hand_key
    }

    /// PASS 以外の合法手を指した後の (盤面キー, 手駒キー) を、局面を変更せずに計算する。
    #[inline]
    pub(crate) fn keys_after(&self, m: Move) -> (u64, u64) {
        debug_assert!(!m.is_pass());
        let us = self.side_to_move;
        let mut board_key = self.cur_state().board_key ^ zobrist_side();
        let mut hand_key = self.cur_state().hand_key;
        let to = m.to();

        if m.is_drop() {
            let pt = m.drop_piece_type();
            board_key ^= zobrist_psq(Piece::new(us, pt), to);
            hand_key = hand_key.wrapping_sub(zobrist_hand(us, pt));
        } else {
            let pc = self.piece_on(m.from());
            let moved_after_pc = if m.is_promote() {
                pc.promote().unwrap()
            } else {
                pc
            };
            board_key ^= zobrist_psq(pc, m.from()) ^ zobrist_psq(moved_after_pc, to);

            let captured = self.piece_on(to);
            if captured.is_some() {
                let pt = captured.piece_type().unpromote();
                board_key ^= zobrist_psq(captured, to);
                // do_move と同じく玉は持ち駒にしない (不正な玉取りの手でも hand 表の範囲外を読まない)。
                if pt != PieceType::King {
                    hand_key = hand_key.wrapping_add(zobrist_hand(us, pt));
                }
            }
        }

        (board_key, hand_key)
    }

    /// 盤面の利き数を取得
    #[inline]
    pub fn board_effect(&self, color: Color, sq: Square) -> u8 {
        debug_assert!(!self.board_effects_dirty, "board_effects is dirty");
        self.board_effects.effect(color, sq)
    }

    /// 盤面の利き数マップを取得
    #[inline]
    pub(crate) fn board_effects(&self) -> &BoardEffects {
        debug_assert!(!self.board_effects_dirty, "board_effects is dirty");
        &self.board_effects
    }

    #[inline]
    pub(crate) fn current_board_effects(&self) -> Option<&BoardEffects> {
        if self.board_effects_dirty {
            None
        } else {
            Some(self.board_effects())
        }
    }

    pub(crate) fn compute_board_effects(&self) -> BoardEffects {
        compute_board_effects_and_long_effects(self).0
    }

    /// 利きを読まない探索 (詰みの df-pn など) の間、do_move / undo_move での利きの差分更新を止める。
    /// 再開すると、利きを使う設定なら作り直す
    pub fn pause_board_effects(&mut self, paused: bool) {
        self.board_effects_paused = paused;
        if !paused && Self::should_update_board_effects() {
            self.ensure_board_effects();
        }
    }

    #[inline]
    pub(crate) fn should_update_board_effects() -> bool {
        // Runtime editions can receive an EffectBucket network through a local NNUEEvaluator or
        // after the Position has already advanced, without touching the global NNUE state.
        // Maintaining effects unconditionally makes both paths safe and keeps model reload atomic.
        if cfg!(feature = "nnue-effect-bucket") || cfg!(feature = "nnue-runtime-dimensions") {
            return true;
        }
        // halfkx-arch 無効時は通常探索の利き更新をコンパイル時に除去する。
        // 駒得評価を直接呼ぶ場合は、評価時に利きを作り直す。
        #[cfg(not(feature = "halfkx-arch"))]
        {
            false
        }
        #[cfg(feature = "halfkx-arch")]
        {
            if !crate::eval::is_material_enabled() && crate::nnue::is_nnue_initialized() {
                return false;
            }
            material_needs_board_effects()
        }
    }

    #[inline]
    fn ensure_board_effects(&mut self) {
        if self.board_effects_dirty {
            self.recompute_board_effects();
        }
    }

    pub(crate) fn recompute_board_effects(&mut self) {
        let (effects, long_effects) = compute_board_effects_and_long_effects(self);
        self.board_effects = effects;
        self.long_effects = long_effects;
        self.board_effects_dirty = false;
    }

    #[cfg(debug_assertions)]
    fn debug_verify_board_effects(&self) {
        let (expected, expected_long) = compute_board_effects_and_long_effects(self);
        if expected != self.board_effects {
            for color in [Color::Black, Color::White] {
                for sq in Square::all() {
                    let actual = self.board_effects.effect(color, sq);
                    let want = expected.effect(color, sq);
                    if actual != want {
                        eprintln!(
                            "board_effect mismatch: color={color:?}, sq={sq:?}, actual={actual}, expected={want}, sfen={}",
                            self.to_sfen()
                        );
                        break;
                    }
                }
            }
            panic!("board_effect mismatch");
        }
        if expected_long != self.long_effects {
            for sq in Square::all() {
                let actual = self.long_effects.long_effect16(sq);
                let want = expected_long.long_effect16(sq);
                if actual != want {
                    eprintln!(
                        "long_effect mismatch: sq={sq:?}, actual=0x{actual:04x}, expected=0x{want:04x}, sfen={}",
                        self.to_sfen()
                    );
                    break;
                }
            }
            panic!("long_effect mismatch");
        }
    }

    /// 歩ハッシュ
    #[inline]
    pub fn pawn_key(&self) -> u64 {
        self.cur_state().pawn_key
    }

    /// 小駒ハッシュ
    #[inline]
    pub fn minor_piece_key(&self) -> u64 {
        self.cur_state().minor_piece_key
    }

    /// 歩以外のハッシュ（手番別）
    #[inline]
    pub fn non_pawn_key(&self, c: Color) -> u64 {
        self.cur_state().non_pawn_key[c.index()]
    }

    /// 盤上の指定駒種 (先後両方) の駒×升のハッシュの XOR
    #[inline]
    fn psq_key_of(&self, types: &[PieceType]) -> u64 {
        let mut key = 0;
        for &pt in types {
            for c in [Color::Black, Color::White] {
                let pc = Piece::new(c, pt);
                for sq in self.pieces(c, pt).iter() {
                    key ^= zobrist_psq(pc, sq);
                }
            }
        }
        key
    }

    /// 玉・金・銀 (成った駒を含まない) の配置のハッシュ。
    ///
    /// 補正表の鍵として、使うときだけ求める (`do_move` で差分更新しない)。
    pub fn king_gold_silver_key(&self) -> u64 {
        self.psq_key_of(&[PieceType::King, PieceType::Gold, PieceType::Silver])
    }

    /// 桂・角・飛・馬・龍の配置と、持ち駒の桂・角・飛の枚数のハッシュ。
    ///
    /// 補正表の鍵として、使うときだけ求める (`do_move` で差分更新しない)。
    pub fn knight_bishop_rook_key(&self) -> u64 {
        let mut key = self.psq_key_of(&[
            PieceType::Knight,
            PieceType::Bishop,
            PieceType::Rook,
            PieceType::Horse,
            PieceType::Dragon,
        ]);
        for c in [Color::Black, Color::White] {
            let hand = self.hand[c.index()];
            for pt in [PieceType::Knight, PieceType::Bishop, PieceType::Rook] {
                key = key.wrapping_add(zobrist_hand(c, pt).wrapping_mul(u64::from(hand.count(pt))));
            }
        }
        key
    }

    /// 両玉の位置と両者の持ち駒のハッシュ。補正表の鍵。
    pub fn king_hand_key(&self) -> u64 {
        self.cur_state().hand_key ^ self.psq_key_of(&[PieceType::King])
    }

    /// 玉・歩・飛・龍の配置のハッシュ。補正表の鍵。
    pub fn king_pawn_rook_key(&self) -> u64 {
        self.pawn_key() ^ self.psq_key_of(&[PieceType::King, PieceType::Rook, PieceType::Dragon])
    }

    /// `near` 手前と `far` 手前 (`near < far`) の局面の [`Position::key`] の XOR。補正表の鍵。
    ///
    /// 2 つの局面の間に null move・パスがあるか、履歴がそこまで遡れなければ `None`。
    /// null move を挟むと XOR が手番の鍵などの定数になり、多くの局面が同じ entry に集まるため。
    pub fn key_pair_xor(&self, near: usize, far: usize) -> Option<u64> {
        debug_assert!(near < far);
        let mut st = self.cur_state();
        let mut near_key = 0;
        for plies in 0..far {
            if plies == near {
                near_key = st.key();
            }
            if plies >= near && !st.last_move.is_normal() {
                return None;
            }
            st = &self.state_stack[st.previous_index()?];
        }
        Some(near_key ^ st.key())
    }

    // ========== 利き計算 ==========

    /// 指定マスに利いている駒（全手番）
    pub fn attackers_to(&self, sq: Square) -> Bitboard {
        self.attackers_to_occ(sq, self.occupied())
    }

    /// 指定マスに利いている駒（占有指定）
    #[inline(always)]
    pub fn attackers_to_occ(&self, sq: Square, occupied: Bitboard) -> Bitboard {
        self.attackers_to_occ_parts(occupied.p0(), occupied.p1(), sq)
    }

    /// 指定マスに利いている駒（占有を下位・上位の u64 で指定）
    ///
    /// 占有を先に渡し、Win64 でも両半分を汎用レジスタで受け取る。
    /// 利き計算本体は呼び出し元のコードサイズを抑えるためインライン化しない。
    ///
    /// silverEffect で HDK の斜め近接利き、
    /// goldEffect で HDK の直線近接利きを捕捉し、
    /// 個別の king_effect / horse近接 / dragon近接 を不要にする。
    /// また rook_effect を再利用して lance_effect の個別スライド計算を省略。
    #[inline(never)]
    fn attackers_to_occ_parts(&self, lo: u64, hi: u64, sq: Square) -> Bitboard {
        let occupied = Bitboard::from_u64_pair(lo, hi);
        let silver_hdk = self.pieces_pt(PieceType::Silver) | self.hdk_bb;
        let golds_hdk = self.golds_bb | self.hdk_bb;

        // 先手の攻め駒: 後手方向の effect で逆引き → pieces_c(Black) でフィルタ
        let black_attackers = ((pawn_effect(Color::White, sq) & self.pieces_pt(PieceType::Pawn))
            | (knight_effect(Color::White, sq) & self.pieces_pt(PieceType::Knight))
            | (silver_effect(Color::White, sq) & silver_hdk)
            | (gold_effect(Color::White, sq) & golds_hdk))
            & self.pieces_c(Color::Black);

        // 後手の攻め駒: 先手方向の effect で逆引き → pieces_c(White) でフィルタ
        let white_attackers = ((pawn_effect(Color::Black, sq) & self.pieces_pt(PieceType::Pawn))
            | (knight_effect(Color::Black, sq) & self.pieces_pt(PieceType::Knight))
            | (silver_effect(Color::Black, sq) & silver_hdk)
            | (gold_effect(Color::Black, sq) & golds_hdk))
            & self.pieces_c(Color::White);

        // 角・馬のスライド利き
        let bishop = bishop_effect(sq, occupied) & self.bishop_horse_bb;

        // 飛・龍 + 香: rookEffect を再利用して lance_effect の個別計算を省略
        let rook_eff = rook_effect(sq, occupied);
        let rook_lance = rook_eff
            & (self.rook_dragon_bb
                | (lance_step_effect(Color::White, sq)
                    & self.pieces(Color::Black, PieceType::Lance))
                | (lance_step_effect(Color::Black, sq)
                    & self.pieces(Color::White, PieceType::Lance)));

        black_attackers | white_attackers | bishop | rook_lance
    }

    /// 指定マスに利いている指定手番の駒（占有指定）
    #[inline(always)]
    pub fn attackers_to_color_occ(&self, us: Color, sq: Square, occupied: Bitboard) -> Bitboard {
        self.attackers_to_color_occ_parts(occupied.p0(), occupied.p1(), us, sq)
    }

    // 占有を先に渡し、Win64 でも両半分を汎用レジスタで受け取る。
    // 色は実行時に参照し、色ごとの利き計算本体を生成しない。
    #[inline(never)]
    fn attackers_to_color_occ_parts(&self, lo: u64, hi: u64, us: Color, sq: Square) -> Bitboard {
        let occupied = Bitboard::from_u64_pair(lo, hi);
        let them = !us;
        let silver_hdk = self.pieces_pt(PieceType::Silver) | self.hdk_bb;
        let golds_hdk = self.golds_bb | self.hdk_bb;

        ((pawn_effect(them, sq) & self.pieces_pt(PieceType::Pawn))
            | (knight_effect(them, sq) & self.pieces_pt(PieceType::Knight))
            | (silver_effect(them, sq) & silver_hdk)
            | (gold_effect(them, sq) & golds_hdk)
            | (bishop_effect(sq, occupied) & self.bishop_horse_bb)
            | (rook_effect(sq, occupied)
                & (self.rook_dragon_bb
                    | (lance_step_effect(them, sq) & self.pieces_pt(PieceType::Lance)))))
            & self.pieces_c(us)
    }

    #[inline(always)]
    pub(crate) fn has_attacker(&self, us: Color, sq: Square, occupied: Bitboard) -> bool {
        self.has_attacker_parts::<false>(us, sq, occupied.p0(), occupied.p1(), sq)
    }

    #[inline(always)]
    pub(crate) fn has_attacker_except(
        &self,
        us: Color,
        sq: Square,
        occupied: Bitboard,
        excluded: Square,
    ) -> bool {
        self.has_attacker_parts::<true>(us, sq, occupied.p0(), occupied.p1(), excluded)
    }

    #[inline(never)]
    fn has_attacker_parts<const EXCLUDE: bool>(
        &self,
        us: Color,
        sq: Square,
        lo: u64,
        hi: u64,
        excluded: Square,
    ) -> bool {
        let mut sources = self.pieces_c(us);
        if EXCLUDE {
            sources &= !SQUARE_BB[excluded];
        }
        let them = !us;
        let masks = &STEP_ATTACKS[them.index()][sq.index()];
        let steps = (masks.pawn & self.pieces_pt(PieceType::Pawn))
            | (masks.knight & self.pieces_pt(PieceType::Knight))
            | (masks.silver & (self.pieces_pt(PieceType::Silver) | self.hdk_bb))
            | (masks.gold & (self.golds_bb | self.hdk_bb));
        if (steps & sources).is_not_empty() {
            return true;
        }
        let occupied = Bitboard::from_u64_pair(lo, hi);
        let diagonals = BISHOP_STEP[sq.index()] & self.bishop_horse_bb & sources;
        if diagonals.is_not_empty() && (bishop_effect(sq, occupied) & diagonals).is_not_empty() {
            return true;
        }
        let orthogonals = ((ROOK_STEP[sq.index()] & self.rook_dragon_bb)
            | (lance_step_effect(them, sq) & self.pieces_pt(PieceType::Lance)))
            & sources;
        orthogonals.is_not_empty() && (rook_effect(sq, occupied) & orthogonals).is_not_empty()
    }

    /// 指定マスに利いている指定手番の駒
    pub fn attackers_to_c(&self, sq: Square, c: Color) -> Bitboard {
        self.attackers_to_occ(sq, self.occupied()) & self.pieces_c(c)
    }

    /// 自玉へのピン駒
    #[inline]
    pub fn blockers_for_king(&self, c: Color) -> Bitboard {
        self.cur_state().blockers_for_king[c.index()]
    }

    /// 王手している駒
    #[inline]
    pub fn checkers(&self) -> Bitboard {
        self.cur_state().checkers
    }

    /// 王手されているか
    #[inline]
    pub fn in_check(&self) -> bool {
        !self.cur_state().checkers.is_empty()
    }

    /// 指定駒種で王手となる升
    #[inline]
    pub fn check_squares(&self, pt: PieceType) -> Bitboard {
        match check_sq_index(pt) {
            Some(idx) => {
                // SAFETY: check_sq_index は 0..CHECK_SQUARES_SIZE-1 を返す。
                unsafe { *self.cur_state().check_squares.get_unchecked(idx) }
            }
            None => Bitboard::EMPTY, // King
        }
    }

    /// 現在のpin状態（指定升を除外）
    pub fn pinned_pieces(&self, them: Color, avoid: Square) -> Bitboard {
        self.pinned_pieces_excluding(them, avoid)
    }

    /// fromを取り除いた占有でのpin駒
    ///
    /// avoid升の駒をoccupiedとpinner候補の両方から除外する。
    /// set_check_infoでのpin情報の更新とは異なり、
    /// sniper同士の除外は行わない。
    pub fn pinned_pieces_excluding(&self, them: Color, avoid: Square) -> Bitboard {
        let avoid_bb = Bitboard::from_square(avoid);
        let avoid_not = !avoid_bb;
        let ksq = self.king_square[them.index()];
        let enemy = !them;

        let lance_bb = self.pieces(enemy, PieceType::Lance) & avoid_not;
        let bishop_bb = (self.bishop_horse_bb & self.by_color[enemy.index()]) & avoid_not;
        let rook_bb = (self.rook_dragon_bb & self.by_color[enemy.index()]) & avoid_not;

        let pinners = (lance_step_effect(them, ksq) & lance_bb)
            | (BISHOP_STEP[ksq.index()] & bishop_bb)
            | (ROOK_STEP[ksq.index()] & rook_bb);

        let pieces_without_avoid = self.occupied() & avoid_not;
        let mut result = Bitboard::EMPTY;
        for pinner_sq in pinners.iter() {
            let between = crate::bitboard::between_bb(ksq, pinner_sq) & pieces_without_avoid;
            if !between.more_than_one() {
                result |= between & self.pieces_c(them);
            }
        }
        result
    }

    /// fromの駒を動かしたときに開き王手になるか（簡易判定）
    pub fn discovered(&self, from: Square, to: Square, ksq: Square, pinned: Bitboard) -> bool {
        pinned.contains(from) && !crate::mate::aligned(from, to, ksq)
    }

    // ========== 内部操作 ==========

    /// 盤面に駒を置く。対象升は空升であること。
    pub(super) fn put_piece(&mut self, pc: Piece, sq: Square) {
        self.put_piece_internal(pc, sq);
        self.board_effects_dirty = true;
    }

    /// 差分を128bitまとめて反映し、片側のu64だけを書き換えない。
    /// 直後の128bit読み出しでstore-to-load forwardingを可能にするため、
    /// 64bit半分ずつの更新に簡略化すると性能が退行する。
    #[inline(always)]
    fn xor_bb(dst: &mut Bitboard, mask: Bitboard) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_mm_load_si128, _mm_store_si128, _mm_xor_si128};

            // SAFETY: x86_64ではSSE2が必須。Bitboardはrepr(C, align(16))の16バイトで、
            // 両ポインタは16バイト境界にあり、全域が初期化済み。dstは排他的に借用されている。
            unsafe {
                let ptr = std::ptr::from_mut(dst).cast();
                let value = _mm_load_si128(ptr);
                let delta = _mm_load_si128(std::ptr::from_ref(&mask).cast());
                _mm_store_si128(ptr, _mm_xor_si128(value, delta));
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            *dst ^= mask;
        }
    }

    /// 配置・除去で共通の差分。対象升のビットは配置前に0、除去前に1であること。
    #[inline(always)]
    fn toggle_piece_bitboards(&mut self, pc: Piece, mask: Bitboard) {
        let pt = pc.piece_type();
        debug_assert!((pt as usize) < self.by_type.len());
        // SAFETY: PieceTypeは1..=14、by_typeの長さは15なので範囲内。
        Self::xor_bb(unsafe { self.by_type.get_unchecked_mut(pt as usize) }, mask);
        Self::xor_bb(&mut self.by_color[pc.color()], mask);

        let masks = &COMPOSITE_MASKS[pt as usize];
        Self::xor_bb(&mut self.golds_bb, mask & masks.golds);
        Self::xor_bb(&mut self.bishop_horse_bb, mask & masks.bishop_horse);
        Self::xor_bb(&mut self.rook_dragon_bb, mask & masks.rook_dragon);
        Self::xor_bb(&mut self.hdk_bb, mask & masks.hdk);
    }

    #[inline(always)]
    fn put_piece_internal(&mut self, pc: Piece, sq: Square) {
        debug_assert!(pc.is_some());
        debug_assert!(self.board[sq].is_none());
        debug_assert!(!self.occupied().contains(sq));
        self.board[sq] = pc;
        self.toggle_piece_bitboards(pc, SQUARE_BB[sq]);
    }

    /// 盤面から駒を取り除く
    #[cfg(test)]
    fn remove_piece(&mut self, sq: Square) {
        self.remove_piece_internal(self.board[sq], sq);
        self.board_effects_dirty = true;
    }

    #[inline(always)]
    fn remove_piece_internal(&mut self, pc: Piece, sq: Square) {
        debug_assert!(pc.is_some());
        debug_assert_eq!(self.board[sq], pc);
        debug_assert!(self.by_type[pc.piece_type() as usize].contains(sq));
        debug_assert!(self.by_color[pc.color()].contains(sq));

        self.board[sq] = Piece::NONE;
        self.toggle_piece_bitboards(pc, SQUARE_BB[sq]);
    }

    #[inline(always)]
    fn move_piece_internal(&mut self, pc: Piece, from: Square, to: Square) {
        debug_assert_eq!(self.board[from], pc);
        debug_assert!(self.board[to].is_none());
        self.board[from] = Piece::NONE;
        self.board[to] = pc;
        self.toggle_piece_bitboards(pc, SQUARE_BB[from] | SQUARE_BB[to]);
    }

    /// 占有・玉位置・香のstep利きを共有してpinと王手升を一体更新する。
    /// null moveとPASSでは盤面が変わらないため、親のpin情報を引き継ぐ。
    #[inline(always)]
    pub(super) fn set_check_info<const BOARD_UNCHANGED: bool>(&mut self) {
        self.set_check_info_impl::<BOARD_UNCHANGED, true>();
    }

    #[inline(always)]
    fn compute_king_pins(
        &self,
        color: Color,
        occupied: Bitboard,
        lance_steps: Bitboard,
    ) -> (Bitboard, Bitboard) {
        let king = self.king_square(color);
        let enemy = self.pieces_c(!color);
        let snipers = ((lance_steps & self.pieces_pt(PieceType::Lance))
            | (BISHOP_STEP[king.index()] & self.bishop_horse_bb)
            | (ROOK_STEP[king.index()] & self.rook_dragon_bb))
            & enemy;
        let occupied = occupied & !snipers;
        let mut blockers = Bitboard::EMPTY;
        let mut pinners = Bitboard::EMPTY;
        for sniper in snipers.iter() {
            let between = crate::bitboard::between_bb_aligned(king, sniper) & occupied;
            if between.count() == 1 {
                blockers |= between;
                if (between & enemy).is_empty() {
                    pinners |= SQUARE_BB[sniper.index()];
                }
            }
        }
        (blockers, pinners)
    }

    pub(crate) fn compute_mate_blockers(&self, color: Color) -> Bitboard {
        let lance_steps = lance_step_effect(color, self.king_square(color));
        self.compute_king_pins(color, self.occupied(), lance_steps).0
    }

    #[inline(always)]
    fn set_check_info_impl<const BOARD_UNCHANGED: bool, const CHECK_SQUARES: bool>(&mut self) {
        let occupied = self.occupied();
        let kings = self.king_square;
        let them = !self.side_to_move;
        let lance_steps = [
            lance_step_effect(Color::Black, kings[Color::Black.index()]),
            lance_step_effect(Color::White, kings[Color::White.index()]),
        ];
        let (blockers, pinners) = if BOARD_UNCHANGED {
            let parent = &self.state_stack[self.cur_state().previous];
            (parent.blockers_for_king, parent.pinners)
        } else {
            let (black_blockers, black_pinners) =
                self.compute_king_pins(Color::Black, occupied, lance_steps[0]);
            let (white_blockers, white_pinners) =
                self.compute_king_pins(Color::White, occupied, lance_steps[1]);
            ([black_blockers, white_blockers], [black_pinners, white_pinners])
        };
        let st = self.cur_state_mut();
        st.blockers_for_king = blockers;
        st.pinners = pinners;

        if !CHECK_SQUARES {
            return;
        }
        let ksq = kings[them.index()];
        let rook = rook_effect(ksq, occupied);
        let bishop = bishop_effect(ksq, occupied);
        let king = king_effect(ksq);
        st.check_squares[CS_IDX_PAWN] = pawn_effect(them, ksq);
        st.check_squares[CS_IDX_LANCE] = rook & lance_steps[them.index()];
        st.check_squares[CS_IDX_KNIGHT] = knight_effect(them, ksq);
        st.check_squares[CS_IDX_SILVER] = silver_effect(them, ksq);
        st.check_squares[CS_IDX_BISHOP] = bishop;
        st.check_squares[CS_IDX_ROOK] = rook;
        st.check_squares[CS_IDX_GOLD] = gold_effect(them, ksq);
        st.check_squares[CS_IDX_HORSE] = bishop | king;
        st.check_squares[CS_IDX_DRAGON] = rook | king;
    }

    // ========== パス権 ==========

    /// 指定した手番のパス権残数を取得
    #[inline]
    pub fn pass_rights(&self, color: Color) -> u8 {
        self.cur_state().get_pass_rights(color)
    }

    /// パス権ルールが有効かどうか
    #[inline]
    pub fn is_pass_rights_enabled(&self) -> bool {
        self.pass_rights_enabled
    }

    /// 現在の手番がパス可能か
    ///
    /// 条件:
    /// - パス権ルールが有効
    /// - 王手されていない
    /// - パス権が残っている
    #[inline]
    pub fn can_pass(&self) -> bool {
        self.pass_rights_enabled && !self.in_check() && self.pass_rights(self.side_to_move) > 0
    }

    /// パス権ルールの有効/無効を設定
    ///
    /// 【重要】無効化時に状態を正規化
    /// - `enabled=false` のとき、pass_rights を (0,0) にリセット
    /// - これにより「無効なのにキー体系が異なる」経路を閉じる
    pub fn set_pass_rights_enabled(&mut self, enabled: bool) {
        self.pass_rights_enabled = enabled;

        // 無効化時は状態を正規化（キー互換性を保証）
        if !enabled {
            self.set_pass_rights_pair(0, 0);
        }
    }

    /// 両者のパス権をまとめて設定（初期化用）
    ///
    /// 差分更新により冪等性を保証（同じ値で2回呼んでもkeyは変わらない）
    pub(crate) fn set_pass_rights_pair(&mut self, black: u8, white: u8) {
        let black = black.min(15);
        let white = white.min(15);
        let st = self.cur_state_mut();

        let old_black = st.get_pass_rights(Color::Black);
        let old_white = st.get_pass_rights(Color::White);

        st.set_pass_rights_internal(Color::Black, black);
        st.set_pass_rights_internal(Color::White, white);

        // Zobrist差分更新
        st.board_key ^= zobrist_pass_rights(old_black, old_white);
        st.board_key ^= zobrist_pass_rights(black, white);
    }

    /// パス権付きで局面を初期化（外部向けAPI）
    ///
    /// # Arguments
    /// * `sfen` - SFEN文字列
    /// * `black_rights` - 先手のパス権（0-15）
    /// * `white_rights` - 後手のパス権（0-15）
    pub fn set_sfen_with_pass_rights(
        &mut self,
        sfen: &str,
        black_rights: u8,
        white_rights: u8,
    ) -> Result<(), super::sfen::SfenError> {
        self.set_sfen(sfen)?;
        self.set_pass_rights_enabled(true);
        self.set_pass_rights_pair(black_rights, white_rights);
        Ok(())
    }

    /// パス権ルールを有効化してパス権を設定（外部向けAPI）
    ///
    /// 既に set_sfen() や set_hirate() で局面を設定した後に呼ぶことを想定。
    pub fn enable_pass_rights(&mut self, black_rights: u8, white_rights: u8) {
        self.set_pass_rights_enabled(true);
        self.set_pass_rights_pair(black_rights, white_rights);
    }

    /// 平手初期局面をパス権付きで初期化（外部向けAPI）
    pub fn set_startpos_with_pass_rights(&mut self, black_rights: u8, white_rights: u8) {
        self.set_hirate();
        self.set_pass_rights_enabled(true);
        self.set_pass_rights_pair(black_rights, white_rights);
    }

    // ========== 指し手実行 ==========

    pub(crate) fn do_move_with_prefetch<P: TtPrefetch>(
        &mut self,
        m: Move,
        gives_check: bool,
        prefetcher: &P,
    ) -> DirtyPiece {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        self.do_move_impl::<false, true, true, _>(m, gives_check, true, prefetcher)
    }

    /// 指し手を実行
    ///
    /// DirtyPieceを返す。探索時はAccumulatorStackと同期して使用する。
    /// NNUE評価を使わない場合は無視して良い。
    ///
    /// PASSの場合は do_pass_move に委譲する。
    pub fn do_move(&mut self, m: Move, gives_check: bool) -> DirtyPiece {
        self.do_move_with_prefetch(m, gives_check, &NoPrefetch)
    }

    /// 手番側の玉が無ければ、`checkers` を消す。
    ///
    /// `set_sfen` などの局面の読み込みは、玉の無い側の既定の升 (`king_square`) への利きを
    /// 王手として記録する。玉の省略を許す入力局面では、読み込んだ直後に呼ぶ。
    pub fn clear_checkers_without_king(&mut self) {
        if self.pieces(self.side_to_move, PieceType::King).is_empty() {
            self.cur_state_mut().checkers = Bitboard::EMPTY;
        }
    }

    /// 玉の省略を許す入力局面で、検証済みの指し手を実行する。
    ///
    /// 各色の玉は0〜1枚とし、駒の在庫、移動・成り・手駒・実在する玉の安全、
    /// 玉の捕獲禁止、手数の加算範囲、PASSの可否は呼び出し側で検証する。
    /// 自玉がなければ実行前のstateの `checkers` も消去する。着手後の王手は実在する
    /// 相手玉への全利きから再計算し、玉のない側への王手は記録しない。
    /// 通常の探索では `do_move` を使う。
    pub fn do_move_with_missing_kings(&mut self, m: Move) -> DirtyPiece {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        self.clear_checkers_without_king();
        self.do_move_impl::<true, true, true, _>(m, false, true, &NoPrefetch)
    }

    /// 合法と確かめた指し手を実行する。玉の無い側があれば [`Self::do_move_with_missing_kings`]、
    /// 両方の玉があれば [`Self::do_move`] で指す。棋譜の再生や UI 向けで、探索では使わない。
    pub fn do_move_allowing_missing_kings(&mut self, m: Move) -> DirtyPiece {
        if self.pieces(Color::Black, PieceType::King).is_empty()
            || self.pieces(Color::White, PieceType::King).is_empty()
        {
            self.do_move_with_missing_kings(m)
        } else {
            let gives_check = self.gives_check(m);
            self.do_move(m, gives_check)
        }
    }

    /// 短手数の詰み探索用に、盤面・ハッシュ・王手・反復の状態を進める。ピンと王手升の更新は遅らせる。
    ///
    /// 評価用の駒リストと利きマップは更新しない。この間は評価や通常の着手をせず、
    /// `undo_move_for_mate` で逆順にすべて戻す。PASS は対象外。
    /// `track_hand_repetition` を無効にした枝では `repetition_state` を参照しない。
    /// 王手フラグが真の着手には親局面のピンと王手升が必要。
    /// 着手先でそれらを参照する前に `prepare_mate_check_info` を呼ぶ。
    pub fn do_move_for_short_mate(
        &mut self,
        m: Move,
        gives_check: bool,
        track_hand_repetition: bool,
    ) {
        assert!(!m.is_pass());
        self.do_move_impl::<false, false, false, _>(
            m,
            gives_check,
            track_hand_repetition,
            &NoPrefetch,
        );
        #[cfg(debug_assertions)]
        {
            self.short_mate_depth += 1;
        }
    }

    /// 詰み探索で遅延したピンと王手升の情報を構築する。
    /// `CHECK_SQUARES` が偽ならピンだけを構築する。
    pub fn prepare_mate_check_info<const CHECK_SQUARES: bool>(&mut self) {
        self.set_check_info_impl::<false, CHECK_SQUARES>();
    }

    fn do_move_impl<
        const ALLOW_MISSING_KINGS: bool,
        const UPDATE_EVAL: bool,
        const CHECK_INFO: bool,
        P: TtPrefetch,
    >(
        &mut self,
        m: Move,
        gives_check: bool,
        track_hand_repetition: bool,
        prefetcher: &P,
    ) -> DirtyPiece {
        // PASSの場合は do_pass_move に委譲
        if m.is_pass() {
            return self.do_pass_move_impl::<ALLOW_MISSING_KINGS>();
        }

        let us = self.side_to_move;
        let them = !us;
        let (next_board_key, next_hand_key) = self.keys_after(m);
        prefetcher.prefetch(next_board_key ^ next_hand_key, them);
        let update_board_effects =
            UPDATE_EVAL && !self.board_effects_paused && Self::should_update_board_effects();

        // 1. 次のStateInfo slotへ、引き継ぐフィールドだけを直接コピーする。
        self.push_partial_state_in_place();
        // NNUE用のDirtyPieceはローカルで構築して返す
        let mut dirty_piece = DirtyPiece::new();
        let mut material_value = self.cur_state().material_value.raw();

        // 2. 局面情報の更新
        self.game_ply += 1;
        let st = self.cur_state_mut();
        st.plies_from_null += 1;
        st.board_key = next_board_key;
        st.hand_key = next_hand_key;

        // 3. 駒の移動
        let mut moved_from: Option<Square> = None;
        let moved_to: Square;
        let moved_after_pc: Piece;

        if update_board_effects {
            self.ensure_board_effects();
        } else if UPDATE_EVAL {
            self.board_effects_dirty = true;
        }

        if m.is_drop() {
            let pt = m.drop_piece_type();
            let to = m.to();
            let pc = Piece::new(us, pt);
            moved_to = to;
            moved_after_pc = pc;

            if update_board_effects {
                let occupied_before = self.occupied();
                update_by_dropping_piece(
                    &mut self.board_effects,
                    &mut self.long_effects,
                    occupied_before,
                    to,
                    pc,
                );
            }

            // 手駒から減らす
            self.hand[us.index()] = self.hand[us.index()].sub(pt);

            // 盤上に配置
            self.put_piece_internal(pc, to);
            let st = self.cur_state_mut();
            st.captured_piece = Piece::NONE;
            st.quiet_ply = 0;
            if UPDATE_EVAL {
                Self::xor_partial_keys(st, pc, to);
            }

            if UPDATE_EVAL {
                let old_count = (self.hand[us.index()].count(pt) + 1) as u8;
                let old_bp = ExtBonaPiece::from_hand(us, pt, old_count);
                let piece_no = self.piece_list.piece_no_of_hand(old_bp.fb);
                let new_bp = ExtBonaPiece::from_board(pc, to);
                self.piece_list.put_piece_on_board(piece_no, new_bp, to);

                dirty_piece.dirty_num = 1;
                dirty_piece.piece_no[0] = piece_no;
                dirty_piece.changed_piece[0] = ChangedBonaPiece {
                    old_piece: old_bp,
                    new_piece: new_bp,
                };
            }
        } else {
            let from = m.from();
            let to = m.to();
            moved_from = Some(from);
            moved_to = to;
            let pc = self.piece_on(from);
            let captured = self.piece_on(to);

            debug_assert!(
                !m.is_promote() || pc.piece_type().can_promote(),
                "Cannot promote piece {pc:?} (type={:?}) at {from:?} with move {} in position {}\n\
                 move raw bits: 0x{:08x}, is_drop={}, is_promote={}",
                pc.piece_type(),
                m.to_usi(),
                self.to_sfen(),
                m.raw(),
                m.is_drop(),
                m.is_promote()
            );

            moved_after_pc = if m.is_promote() {
                pc.promote().unwrap()
            } else {
                pc
            };
            if update_board_effects {
                let occupied_before = self.occupied();
                if captured.is_some() {
                    update_by_capturing_piece(
                        &mut self.board_effects,
                        &mut self.long_effects,
                        occupied_before,
                        from,
                        to,
                        pc,
                        moved_after_pc,
                        captured,
                    );
                } else {
                    update_by_no_capturing_piece(
                        &mut self.board_effects,
                        &mut self.long_effects,
                        occupied_before,
                        from,
                        to,
                        pc,
                        moved_after_pc,
                    );
                }
            }

            // 駒を取る場合
            if captured.is_some() {
                let captured_pt = captured.piece_type().unpromote();
                debug_assert!(
                    captured_pt != PieceType::King,
                    "illegal capture of king at {} by move {} in position {}",
                    to.to_usi(),
                    m.to_usi(),
                    self.to_sfen()
                );

                self.remove_piece_internal(captured, to);

                // material_value: 盤上から駒が消える
                if UPDATE_EVAL {
                    material_value -= signed_piece_value(captured);
                }

                // 手駒に追加（成駒は生駒に戻す）
                if matches!(
                    captured_pt,
                    PieceType::Pawn
                        | PieceType::Lance
                        | PieceType::Knight
                        | PieceType::Silver
                        | PieceType::Gold
                        | PieceType::Bishop
                        | PieceType::Rook
                ) {
                    self.hand[us.index()] = self.hand[us.index()].add(captured_pt);
                    if UPDATE_EVAL {
                        material_value += hand_piece_value(us, captured_pt);
                    }
                }

                if UPDATE_EVAL {
                    let piece_no_cap = self.piece_list.piece_no_of_board(to);
                    let old_bp_cap = self.piece_list.bona_piece(piece_no_cap);
                    let new_count = self.hand[us.index()].count(captured_pt) as u8;
                    let new_bp_cap = ExtBonaPiece::from_hand(us, captured_pt, new_count);
                    self.piece_list.put_piece_on_hand(piece_no_cap, new_bp_cap);

                    dirty_piece.piece_no[1] = piece_no_cap;
                    dirty_piece.changed_piece[1] = ChangedBonaPiece {
                        old_piece: old_bp_cap,
                        new_piece: new_bp_cap,
                    };
                }
            }
            dirty_piece.dirty_num = if captured.is_some() { 2 } else { 1 };

            // 駒を移動
            if !m.is_promote() {
                self.move_piece_internal(pc, from, to);
            } else {
                self.remove_piece_internal(pc, from);
                self.put_piece_internal(moved_after_pc, to);
            }
            let st = self.cur_state_mut();
            st.captured_piece = captured;
            st.quiet_ply = if captured.is_some() || pc.piece_type() == PieceType::Pawn {
                0
            } else {
                st.quiet_ply.saturating_add(1)
            };
            if UPDATE_EVAL {
                if captured.is_some() {
                    Self::xor_partial_keys(st, captured, to);
                }
                Self::xor_partial_keys(st, pc, from);
                Self::xor_partial_keys(st, moved_after_pc, to);
            }

            // 成りによるmaterial差分
            if UPDATE_EVAL && moved_after_pc != pc {
                material_value += signed_piece_value(moved_after_pc) - signed_piece_value(pc);
            }

            // 玉の移動
            if pc.piece_type() == PieceType::King {
                self.king_square[us.index()] = to;
                dirty_piece.king_moved[us.index()] = true;
            }

            if UPDATE_EVAL {
                let piece_no_moved = self.piece_list.piece_no_of_board(from);
                let old_bp_moved = self.piece_list.bona_piece(piece_no_moved);
                let new_bp_moved = ExtBonaPiece::from_board(moved_after_pc, to);
                self.piece_list.put_piece_on_board(piece_no_moved, new_bp_moved, to);

                // DirtyPiece: 動いた駒（[0]に記録）
                dirty_piece.piece_no[0] = piece_no_moved;
                dirty_piece.changed_piece[0] = ChangedBonaPiece {
                    old_piece: old_bp_moved,
                    new_piece: new_bp_moved,
                };
            }
        }

        // 4. 王手している駒を求める
        let mut checkers = Bitboard::EMPTY;
        if ALLOW_MISSING_KINGS {
            // 入力局面では相手玉が既に王手されている場合があり、着手による差分だけでは足りない。
            if !self.pieces(them, PieceType::King).is_empty() {
                checkers = self.attackers_to_c(self.king_square[them.index()], us);
            }
        } else if gives_check {
            let ksq = self.king_square[them.index()];
            let prev_state = &self.state_stack[self.cur_state().previous];
            // 直接王手: 手を進める前の局面の王手升を使う。玉は直接王手しない。
            if let Some(idx) = check_sq_index(moved_after_pc.piece_type()) {
                checkers = prev_state.check_squares[idx] & SQUARE_BB[moved_to];
            }

            // 開き王手（動かした駒が遮断駒だった場合）
            // discovered(from, to, ksq, blockers) と同等の判定
            // - fromがblockersに含まれている
            // - from, to, ksq が同一直線上にない（aligned でない）場合のみ開き王手
            if let Some(from_sq) = moved_from
                && prev_state.blockers_for_king[them.index()].contains(from_sq)
                && !crate::mate::aligned(from_sq, moved_to, ksq)
                && let Some(dir) = crate::bitboard::direct_of(ksq, from_sq)
            {
                let ray = crate::bitboard::direct_effect(from_sq, dir, self.occupied());
                checkers |= ray & self.pieces_c(us);
            }
        }
        // 通常探索では呼び出し側のgives_checkを前提に差分更新し、
        // 王手にならない手でattackers_to_c()を呼ばずに済ませる。
        debug_assert!(
            {
                let expected =
                    if ALLOW_MISSING_KINGS && self.pieces(them, PieceType::King).is_empty() {
                        Bitboard::EMPTY
                    } else {
                        self.attackers_to_c(self.king_square[them.index()], us)
                    };
                let result = if ALLOW_MISSING_KINGS || gives_check {
                    checkers == expected
                } else {
                    expected.is_empty()
                };
                if !result {
                    eprintln!(
                        "gives_check mismatch: gives_check={gives_check}, checkers={checkers:?}, actual={expected:?}"
                    );
                }
                result
            },
            "gives_check mismatch detected"
        );
        let is_check = !checkers.is_empty();
        // 5. 連続王手カウンタの更新
        // 受け手側はpush_partial_state_in_place()で引き継いでいるため、リセットしない。
        let hand_snapshot = self.hand[them.index()];
        let st = self.cur_state_mut();
        let continuous = &mut st.continuous_check[us.index()];
        *continuous = if is_check { *continuous + 2 } else { 0 };

        // 6. 王手情報の更新
        st.checkers = checkers;

        // 7. 千日手判定に使う手駒スナップショットを保存
        st.hand_snapshot = hand_snapshot;
        st.material_value = Value::new(material_value);

        // 8. StateInfoの残りを更新（previous/state_idxは手の実行前に設定済み）
        st.last_move = m;

        // 9. 手番交代
        self.side_to_move = them;

        // 10. 繰り返し情報の更新
        if UPDATE_EVAL || track_hand_repetition {
            self.update_repetition_info();
        }

        // 11. 両色のpinと王手升をまとめて更新する。
        if CHECK_INFO {
            self.set_check_info::<false>();
        }

        #[cfg(debug_assertions)]
        if update_board_effects {
            self.debug_verify_board_effects();
        }

        dirty_piece
    }

    /// 指し手を戻す
    ///
    /// PASSの場合は undo_pass_move に委譲する。
    pub fn undo_move(&mut self, m: Move) {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        self.undo_move_impl::<true>(m);
    }

    /// `do_move_for_short_mate` で進めた指し手を戻す。
    pub fn undo_move_for_mate(&mut self, m: Move) {
        assert!(!m.is_pass());
        #[cfg(debug_assertions)]
        debug_assert!(self.short_mate_depth > 0, "no short-mate move to undo");
        self.undo_move_impl::<false>(m);
        #[cfg(debug_assertions)]
        {
            self.short_mate_depth -= 1;
        }
    }

    fn undo_move_impl<const UPDATE_EVAL: bool>(&mut self, m: Move) {
        if m.is_pass() {
            return self.undo_pass_move();
        }

        // 1. 手番を戻す
        self.side_to_move = !self.side_to_move;
        self.game_ply -= 1;
        let us = self.side_to_move;
        let captured = self.cur_state().captured_piece;
        let prev_idx = self.cur_state().previous;
        assert_ne!(prev_idx, StateInfo::NO_PREVIOUS, "No previous state for undo");
        let update_board_effects =
            UPDATE_EVAL && !self.board_effects_paused && Self::should_update_board_effects();
        if update_board_effects {
            self.ensure_board_effects();
        } else if UPDATE_EVAL {
            self.board_effects_dirty = true;
        }

        // 2. 駒の移動を戻す
        if m.is_drop() {
            let pt = m.drop_piece_type();
            let to = m.to();
            let moved_pc = self.piece_on(to);

            // 盤上から除去
            self.remove_piece_internal(moved_pc, to);
            // 手駒に戻す
            self.hand[us] = self.hand[us].add(pt);

            if UPDATE_EVAL {
                let piece_no = self.piece_list.piece_no_of_board(to);
                let new_count = self.hand[us].count(pt) as u8;
                let hand_bp = ExtBonaPiece::from_hand(us, pt, new_count);
                self.piece_list.put_piece_on_hand(piece_no, hand_bp);
            }

            if update_board_effects {
                let occupied_after = self.occupied();
                rewind_by_dropping_piece(
                    &mut self.board_effects,
                    &mut self.long_effects,
                    occupied_after,
                    to,
                    moved_pc,
                );
            }
        } else {
            let from = m.from();
            let to = m.to();
            let moved_pc = self.piece_on(to);
            let original_pc = if m.is_promote() {
                moved_pc.unpromote()
            } else {
                moved_pc
            };

            let piece_no_moved = UPDATE_EVAL.then(|| self.piece_list.piece_no_of_board(to));

            if captured.is_some() {
                let cap_pt = captured.piece_type().unpromote();

                // 駒を元の位置に戻す
                if !m.is_promote() {
                    self.move_piece_internal(moved_pc, to, from);
                } else {
                    self.remove_piece_internal(moved_pc, to);
                    self.put_piece_internal(original_pc, from);
                }
                self.put_piece_internal(captured, to);
                // 手駒から除去
                self.hand[us] = self.hand[us].sub(cap_pt);

                if let Some(piece_no_moved) = piece_no_moved {
                    let hand_count = (self.hand[us].count(cap_pt) + 1) as u8;
                    let hand_bp_fb = crate::nnue::BonaPiece::from_hand_piece(
                        Color::Black,
                        us,
                        cap_pt,
                        hand_count,
                    );
                    let piece_no_cap = self.piece_list.piece_no_of_hand(hand_bp_fb);
                    let cap_board_bp = ExtBonaPiece::from_board(captured, to);
                    let from_bp = ExtBonaPiece::from_board(original_pc, from);
                    self.piece_list.put_piece_on_board(piece_no_cap, cap_board_bp, to);
                    self.piece_list.put_piece_on_board(piece_no_moved, from_bp, from);
                }

                // 玉の移動を戻す
                if original_pc.piece_type() == PieceType::King {
                    self.king_square[us.index()] = from;
                }

                if update_board_effects {
                    let occupied_after = self.occupied();
                    rewind_by_capturing_piece(
                        &mut self.board_effects,
                        &mut self.long_effects,
                        occupied_after,
                        from,
                        to,
                        original_pc,
                        moved_pc,
                        captured,
                    );
                }
            } else {
                // 駒を元の位置に戻す
                if !m.is_promote() {
                    self.move_piece_internal(moved_pc, to, from);
                } else {
                    self.remove_piece_internal(moved_pc, to);
                    self.put_piece_internal(original_pc, from);
                }

                if let Some(piece_no_moved) = piece_no_moved {
                    let from_bp = ExtBonaPiece::from_board(original_pc, from);
                    self.piece_list.put_piece_on_board(piece_no_moved, from_bp, from);
                }

                // 玉の移動を戻す
                if original_pc.piece_type() == PieceType::King {
                    self.king_square[us.index()] = from;
                }

                if update_board_effects {
                    let occupied_after = self.occupied();
                    rewind_by_no_capturing_piece(
                        &mut self.board_effects,
                        &mut self.long_effects,
                        occupied_after,
                        from,
                        to,
                        original_pc,
                        moved_pc,
                    );
                }
            }
        }

        // 3. StateInfoを戻す
        self.state_idx = prev_idx;

        #[cfg(debug_assertions)]
        if update_board_effects {
            self.debug_verify_board_effects();
        }
    }

    /// null moveを実行
    pub fn do_null_move(&mut self) {
        let noop = NoPrefetch;
        self.do_null_move_with_prefetch(&noop);
    }

    pub(crate) fn do_null_move_with_prefetch<P: TtPrefetch>(&mut self, prefetcher: &P) {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        // update_repetition_info を呼ばないため、repetition 系フィールドの初期化は
        // partial_clone の zero クリアに依存している。in-place 化する場合は要注意。
        let mut new_state = self.cur_state().partial_clone();

        new_state.board_key ^= zobrist_side();
        new_state.plies_from_null = 0;
        new_state.captured_piece = Piece::NONE;
        new_state.last_move = Move::NULL;
        new_state.hand_snapshot = self.hand[(!self.side_to_move).index()];

        let next_side = !self.side_to_move;
        prefetcher.prefetch(new_state.key(), next_side);

        self.side_to_move = next_side;

        self.push_state(new_state);

        // null move後は王手されていないはず
        self.cur_state_mut().checkers = Bitboard::EMPTY;

        self.set_check_info::<true>();
    }

    /// null moveを戻す
    pub fn undo_null_move(&mut self) {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        self.side_to_move = !self.side_to_move;
        let prev_idx = self.cur_state().previous;
        assert_ne!(prev_idx, StateInfo::NO_PREVIOUS, "No previous state for undo_null_move");
        self.state_idx = prev_idx;
    }

    /// パス手を実行
    ///
    /// 【重要】
    /// - checkers は正しく再計算する（相手が王手をかけたままパス可能なため）
    /// - ハッシュ更新は StateInfo 更新前に差分計算
    /// - assert! で release ビルドでも不正入力を検出
    pub fn do_pass_move(&mut self) -> DirtyPiece {
        self.do_pass_move_impl::<false>()
    }

    fn do_pass_move_impl<const ALLOW_MISSING_KINGS: bool>(&mut self) -> DirtyPiece {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        // release ビルドでも検出
        assert!(self.can_pass(), "Cannot pass: rule disabled, in check, or no pass rights");

        let us = self.side_to_move;
        let them = !us;

        // 1. partial_clone で StateInfo をコピー
        let mut new_state = self.cur_state().partial_clone();

        // 2. パス権のZobrist差分を計算（変更前に取得）
        let old_black = new_state.get_pass_rights(Color::Black);
        let old_white = new_state.get_pass_rights(Color::White);

        // 3. パス権を消費（checked_sub で underflow 防止）
        let new_black = if us == Color::Black {
            old_black.checked_sub(1).expect("Black pass rights underflow")
        } else {
            old_black
        };
        let new_white = if us == Color::White {
            old_white.checked_sub(1).expect("White pass rights underflow")
        } else {
            old_white
        };
        new_state.set_pass_rights_internal(Color::Black, new_black);
        new_state.set_pass_rights_internal(Color::White, new_white);

        // 4. Zobristキー更新（手番 + パス権）
        new_state.board_key ^= zobrist_side();
        new_state.board_key ^= zobrist_pass_rights(old_black, old_white);
        new_state.board_key ^= zobrist_pass_rights(new_black, new_white);

        // 5. その他の StateInfo 更新
        new_state.captured_piece = Piece::NONE;
        new_state.last_move = Move::PASS;
        new_state.hand_snapshot = self.hand[them.index()];
        // パスは合法手なので通常の手と同様にカウントを進める（千日手検出のため）
        // ※ do_null_move（探索用）とは異なり、0リセットしない
        new_state.plies_from_null += 1;
        new_state.quiet_ply = new_state.quiet_ply.saturating_add(1);

        // 6. 連続王手カウンタ: パスが王手を維持する場合はカウンタを更新
        // （自分が相手玉に攻撃している場合、パス後も相手は王手状態）
        let their_king = self.king_square(them);
        let gives_check = (!ALLOW_MISSING_KINGS || !self.pieces(them, PieceType::King).is_empty())
            && !self.attackers_to_c(their_king, us).is_empty();
        if gives_check {
            // 王手を維持するので、連続王手カウンタを更新（do_moveと同様）
            new_state.continuous_check[us.index()] += 2;
        } else {
            new_state.continuous_check[us.index()] = 0;
        }

        // 7. 手番交代
        self.side_to_move = them;
        self.game_ply += 1;

        // 8. push_state で StateInfo を積む
        self.push_state(new_state);

        // 9. 【重要】checkers を正しく計算
        // （相手が王手をかけたままパスした場合、こちらは王手状態になる）
        // Note: side_to_move は既に them に変更済み
        self.cur_state_mut().checkers =
            if ALLOW_MISSING_KINGS && self.pieces(them, PieceType::King).is_empty() {
                Bitboard::EMPTY
            } else {
                self.attackers_to_c(self.king_square(self.side_to_move), !self.side_to_move)
            };

        // 10. pinは親から引き継ぎ、王手升を更新
        self.set_check_info::<true>();

        // 11. 繰り返し情報を更新
        self.update_repetition_info();

        // PASSは盤面変化なしのため、DirtyPiece は空で返す
        DirtyPiece::new()
    }

    /// パス手を戻す
    pub fn undo_pass_move(&mut self) {
        #[cfg(debug_assertions)]
        self.debug_assert_no_short_mate_moves();
        self.side_to_move = !self.side_to_move;
        self.game_ply -= 1;

        let prev_idx = self.cur_state().previous;
        assert_ne!(prev_idx, StateInfo::NO_PREVIOUS, "No previous state for undo_pass_move");
        self.state_idx = prev_idx;
    }

    /// 繰り返し情報を更新（最大16手遡り）
    fn update_repetition_info(&mut self) {
        // 初期化
        let side = self.side_to_move;
        let current_idx = self.state_idx;
        let (plies_from_null, board_key, repetition_tags, hand_snapshot, cc_side, cc_opp) = {
            let st = self.cur_state();
            (
                st.plies_from_null,
                st.board_key,
                st.repetition_tags,
                st.hand_snapshot,
                st.continuous_check[side.index()],
                st.continuous_check[(!side).index()],
            )
        };

        // push_state() は常に current_idx + 1 へ保存するため、同一局面履歴上の
        // n手前は state_stack[current_idx - n] にある。
        debug_assert!(current_idx == 0 || self.cur_state().previous == current_idx - 1);
        let max_back = plies_from_null.min(16).min(current_idx as i32);
        let mut repetition = 0;
        let mut repetition_times = 0;
        let mut repetition_type = RepetitionState::None;

        if max_back >= 4 && may_match_repetition_tags(repetition_tags, board_key) {
            // 千日手は最短4手で成立するため4手前から比較開始
            let mut dist = 4;
            while dist <= max_back {
                let st_idx = current_idx - dist as usize;
                debug_assert!(st_idx < self.state_stack.len());
                // SAFETY: dist <= max_back <= current_idx、かつ cur_state の不変条件より
                //         current_idx < state_stack.len() なので範囲内。
                let stp = unsafe { self.state_stack.get_unchecked(st_idx) };
                if stp.board_key == board_key {
                    let prev_hand = stp.hand_snapshot;
                    let cur_hand = hand_snapshot;

                    if cur_hand == prev_hand {
                        let times = stp.repetition_times + 1;
                        repetition_times = times;
                        repetition = if times >= 3 { -dist } else { dist };

                        let mut rep_type = if dist <= cc_side {
                            RepetitionState::Lose
                        } else if dist <= cc_opp {
                            RepetitionState::Win
                        } else {
                            RepetitionState::Draw
                        };

                        if stp.repetition_times > 0 && stp.repetition_type != rep_type {
                            rep_type = RepetitionState::Draw;
                        }

                        repetition_type = rep_type;
                        break;
                    }

                    if cur_hand.is_superior_or_equal(prev_hand) {
                        repetition_type = RepetitionState::Superior;
                        repetition = dist;
                        break;
                    }

                    if prev_hand.is_superior_or_equal(cur_hand) {
                        repetition_type = RepetitionState::Inferior;
                        repetition = dist;
                        break;
                    }
                }

                dist += 2;
            }
        }

        let st = self.cur_state_mut();
        st.repetition = repetition;
        st.repetition_times = repetition_times;
        st.repetition_type = repetition_type;
    }

    /// 王手になるかどうか
    ///
    /// PASSの場合：自分が相手玉に王手をかけている状態なら true
    /// （パス後、相手が王手状態になるため）
    pub fn gives_check(&self, m: Move) -> bool {
        if m.is_pass() {
            return self.pass_gives_check();
        }

        let us = self.side_to_move;
        let to = m.to();
        let st = self.cur_state();
        let checks_directly = |pt: PieceType| {
            check_sq_index(pt)
                .is_some_and(|idx| (st.check_squares[idx] & SQUARE_BB[to]).is_not_empty())
        };

        if m.is_drop() {
            // 打ち駒の場合：打った駒が王手マスにあるか
            let pt = m.drop_piece_type();
            return checks_directly(pt);
        }

        let from = m.from();
        let pc = self.piece_on(from);
        let pt = pc.piece_type();

        // 直接王手：移動先が王手マスにあるか
        let moved_pt = if m.is_promote() {
            pt.promote().unwrap_or(pt)
        } else {
            pt
        };
        if checks_directly(moved_pt) {
            return true;
        }

        // 開き王手：fromがblockerで、fromが王との直線上から外れるか
        let them = !us;
        let ksq = self.king_square[them];
        // blockers_for_king には敵駒も含まれるが、from にいるのは自駒なので絞り込みは要らない
        debug_assert!(self.pieces_c(us).contains(from));

        if (st.blockers_for_king[them.index()] & SQUARE_BB[from]).is_not_empty() {
            // fromが王との直線上にある場合、toも同じ直線上にないと開き王手
            // line_bb()の動的計算を避け、direct_of()による方向一致判定に置き換え
            let dir_from = crate::bitboard::direct_of(ksq, from);
            // blockerは必ず玉との直線上にある（blockers_for_kingの仕様保証）
            debug_assert!(
                dir_from.is_some(),
                "blocker at {from:?} must be on line with king at {ksq:?}"
            );
            let dir_to = crate::bitboard::direct_of(ksq, to);
            if dir_from != dir_to {
                return true;
            }
        }

        false
    }

    /// PASS で王手になるか (自分が相手玉に利きを付けているか)。
    /// 通常手の判定にレジスタの退避を持ち込まないよう、`gives_check` に展開しない。
    #[cold]
    #[inline(never)]
    fn pass_gives_check(&self) -> bool {
        let us = self.side_to_move;
        self.attackers_to_c(self.king_square(!us), us).is_not_empty()
    }

    /// 1手詰めを検出（該当手があれば返す。なければ Move::NONE）
    pub fn mate_1ply(&mut self) -> Move {
        crate::mate::mate_1ply(self).unwrap_or(Move::NONE)
    }

    /// 逆王手にならない短手数詰みの応手の直後に、必要なピンだけ計算して1手詰めを調べる。
    pub fn mate_1ply_with_lazy_pins(&self) -> Move {
        crate::mate::mate_1ply_with_lazy_pins(self).unwrap_or(Move::NONE)
    }

    // =========================================================================
    // 入玉宣言勝ち
    // =========================================================================

    /// 敵陣のBitboard（先手なら1-3段目、後手なら7-9段目）
    pub(crate) fn enemy_field(us: Color) -> Bitboard {
        match us {
            Color::Black => RANK_BB[0] | RANK_BB[1] | RANK_BB[2],
            Color::White => RANK_BB[6] | RANK_BB[7] | RANK_BB[8],
        }
    }

    /// 入玉宣言勝ちの必要条件 (ルールがあり、手番側の玉が敵陣三段にいる) だけを判定する。
    ///
    /// 偽なら `declaration_win` は必ず `Move::NONE` を返す (トライルールで宣言できるのもトライ升に
    /// 隣接する玉で、その玉は敵陣三段にいる)。探索の全ノードで `declaration_win` を呼ぶ前の絞り込みに使う。
    #[inline(always)]
    pub fn declaration_possible(&self, rule: EnteringKingRule) -> bool {
        let us = self.side_to_move();
        rule != EnteringKingRule::None && self.king_square(us).rank().can_promote(us)
    }

    /// 入玉宣言勝ちの判定
    ///
    /// 条件を満たしていれば `Move::WIN`（24/27点法）または玉の移動手（トライルール）を返す。
    /// 条件を満たさなければ `Move::NONE` を返す。
    pub fn declaration_win(&self, rule: EnteringKingRule) -> Move {
        if rule == EnteringKingRule::None {
            return Move::NONE;
        }

        let us = self.side_to_move();

        // トライルール: 別ロジック
        if rule == EnteringKingRule::TryRule {
            return self.try_rule_move(us);
        }

        // --- 24/27 点法の宣言勝ち判定 ---

        // 探索の各ノードから呼ばれるため、大半を占める未入玉局面は点数計算の前に弾く。
        if !Self::enemy_field(us).contains(self.king_square(us)) {
            return Move::NONE;
        }

        let info = self.entering_king_point_info(us);

        // (b) 宣言側の玉が敵陣三段目以内に入っている
        if !info.king_in_enemy {
            return Move::NONE;
        }

        // (e) 宣言側の玉に王手がかかっていない
        if self.in_check() {
            return Move::NONE;
        }

        // (d) 宣言側の敵陣三段目以内の駒は、玉を除いて10枚以上存在する
        if info.enemy_zone_pieces < 10 {
            return Move::NONE;
        }

        // None / TryRule は上部で除外済み
        let required = self
            .declaration_points_required(rule, us)
            .expect("point-based declaration rule");

        if info.points >= required {
            Move::WIN
        } else {
            Move::NONE
        }
    }

    /// 点数法の入玉宣言に `color` が要る点数。点数法でない規則 (なし・トライルール) では None。
    ///
    /// 駒落ちの規則では、盤上と持駒の合計点が平手の 56 点に足りない分だけ上手 (後手) の必要点を下げる。
    pub fn declaration_points_required(&self, rule: EnteringKingRule, color: Color) -> Option<u32> {
        let required = match rule {
            EnteringKingRule::Point24 | EnteringKingRule::Point24H => 31u32,
            EnteringKingRule::Point27 | EnteringKingRule::Point27H => match color {
                Color::Black => 28,
                Color::White => 27,
            },
            EnteringKingRule::None | EnteringKingRule::TryRule => return None,
        };
        if matches!(rule, EnteringKingRule::Point24H | EnteringKingRule::Point27H)
            && color == Color::White
        {
            let deficit = 56u32.saturating_sub(self.count_total_piece_points());
            return Some(required.saturating_sub(deficit));
        }
        Some(required)
    }

    /// 入玉宣言で使う点数・自玉侵入・敵陣内駒数を返す。
    ///
    /// 点数は大駒（角・馬・飛・龍）を5点、それ以外の玉以外の駒を1点として数える。
    /// 盤上は `color` から見た敵陣三段内の自駒だけを対象にし、持ち駒は全て対象にする。
    pub fn entering_king_point_info(&self, color: Color) -> EnteringKingPointInfo {
        let enemy_field = Self::enemy_field(color);
        let king_in_enemy = enemy_field.contains(self.king_square(color));
        let our_in_enemy = self.pieces_c(color) & enemy_field;
        let kings_in_enemy = (self.pieces(color, PieceType::King) & enemy_field).count();
        let enemy_zone_pieces = our_in_enemy.count() - kings_in_enemy;

        let big_set = PieceTypeSet::bishop_horse() | PieceTypeSet::rook_dragon();
        let big_in_enemy = (self.pieces_c_by_types(color, big_set) & enemy_field).count();
        let h = self.hand(color);
        let points = enemy_zone_pieces
            + big_in_enemy * 4
            + h.count(PieceType::Pawn)
            + h.count(PieceType::Lance)
            + h.count(PieceType::Knight)
            + h.count(PieceType::Silver)
            + h.count(PieceType::Gold)
            + (h.count(PieceType::Bishop) + h.count(PieceType::Rook)) * 5;

        EnteringKingPointInfo {
            points,
            king_in_enemy,
            enemy_zone_pieces,
        }
    }

    /// トライルール: 玉が敵の初期玉位置に移動できるか判定
    ///
    /// 玉が既にトライ升にいる場合は `Move::NONE` を返す。
    /// king_effect に自マスは含まれないため、隣接判定で除外される。
    /// この場合、前の手番でトライ升への移動が成立しておりサーバーが終局を判定するはず。
    fn try_rule_move(&self, us: Color) -> Move {
        let ksq = self.king_square(us);
        let try_sq = match us {
            // 先手: 敵(後手)の初期玉位置 = 5一
            Color::Black => Square::new(File::File5, Rank::Rank1),
            // 後手: 敵(先手)の初期玉位置 = 5九
            Color::White => Square::new(File::File5, Rank::Rank9),
        };

        // (1) 玉がトライ升に隣接しているか（ksq == try_sq の場合も false）
        if !king_effect(ksq).contains(try_sq) {
            return Move::NONE;
        }

        // (2) トライ升に自駒がないか
        if self.pieces_c(us).contains(try_sq) {
            return Move::NONE;
        }

        // (3) トライ升に移動したとき相手に取られないか
        // 自玉を除いた occupied で判定（玉が移動するため）
        let occ_without_king = self.occupied() ^ Bitboard::from_square(ksq);
        let enemy_attackers =
            self.attackers_to_occ(try_sq, occ_without_king) & self.pieces_c(us.opponent());
        if !enemy_attackers.is_empty() {
            return Move::NONE;
        }

        // 玉の移動手を返す（成りなし）
        let king_piece = Piece::new(us, PieceType::King);
        Move::new_move(ksq, try_sq, false).with_piece(king_piece)
    }

    /// 全駒の合計点数（駒落ち判定用）
    ///
    /// 盤上の全駒数(玉含む) + 大駒数×4 + 手駒の合計。
    /// 大駒 = 5点、その他(玉含む) = 1点。平手の場合は 56。
    fn count_total_piece_points(&self) -> u32 {
        let big_set = PieceTypeSet::bishop_horse() | PieceTypeSet::rook_dragon();

        // 盤上: 駒数 + 大駒数 * 4（玉も1点として計上）
        let all_count = self.occupied().count();
        let big_count = self.pieces_by_types(big_set).count();
        let board_score = all_count + big_count * 4;

        // 手駒
        let mut hand_score = 0u32;
        for c in [Color::Black, Color::White] {
            let h = self.hand(c);
            hand_score += h.count(PieceType::Pawn)
                + h.count(PieceType::Lance)
                + h.count(PieceType::Knight)
                + h.count(PieceType::Silver)
                + h.count(PieceType::Gold)
                + (h.count(PieceType::Bishop) + h.count(PieceType::Rook)) * 5;
        }

        board_score + hand_score
    }
}

impl Default for Position {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitboard::{dragon_effect, horse_effect, lance_effect};
    use crate::position::state::CHECK_SQUARES_SIZE;
    use crate::types::{EnteringKingRule, File, Rank};

    fn play_usi(pos: &mut Position, usi: &str) {
        let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
        assert!(pos.pseudo_legal(mv) && pos.is_legal(mv), "{usi}");
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
    }

    fn correction_keys(pos: &Position) -> [u64; 4] {
        [
            pos.king_gold_silver_key(),
            pos.knight_bishop_rook_key(),
            pos.king_hand_key(),
            pos.king_pawn_rook_key(),
        ]
    }

    #[test]
    fn correction_keys_follow_moves_and_previous_keys() {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut keys = vec![pos.key()];
        assert_eq!(pos.key_pair_xor(0, 1), None);

        // 角の取り合い (成り・成った駒の取り返し)、角打ち、玉の移動、undo を通す。
        let moves = ["7g7f", "3c3d", "8h2b+", "3a2b", "B*4e", "5a4b"];
        let mut played = Vec::new();
        for usi in moves {
            let before = correction_keys(&pos);
            let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
            assert!(pos.pseudo_legal(mv) && pos.is_legal(mv), "{usi}");
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);
            played.push(mv);
            keys.push(pos.key());

            let mut fresh = Position::new();
            fresh.set_sfen(&pos.to_sfen()).unwrap();
            assert_eq!(correction_keys(&pos), correction_keys(&fresh), "{usi}");
            let ago = |plies: usize| keys[keys.len() - 1 - plies];
            for (near, far) in [(0, 1), (0, 2), (1, 2), (1, 3)] {
                let expected = (far < keys.len()).then(|| ago(near) ^ ago(far));
                assert_eq!(pos.key_pair_xor(near, far), expected, "{usi} ({near}, {far})");
            }

            let after = correction_keys(&pos);
            let changed: Vec<bool> = before.iter().zip(after).map(|(b, a)| *b != a).collect();
            let expected = match usi {
                // 歩だけ動く: 玉歩飛だけ変わる
                "7g7f" | "3c3d" => [false, false, false, true],
                // 角が馬になって角を取る / 銀が馬を取る / 持ち駒の角を打つ: 持ち駒も変わる
                "8h2b+" => [false, true, true, false],
                "3a2b" => [true, true, true, false],
                "B*4e" => [false, true, true, false],
                // 玉が動く
                "5a4b" => [true, false, true, true],
                _ => unreachable!(),
            };
            assert_eq!(changed, expected, "{usi}");
        }
        for mv in played.into_iter().rev() {
            pos.undo_move(mv);
        }
        let mut hirate = Position::new();
        hirate.set_hirate();
        assert_eq!(correction_keys(&pos), correction_keys(&hirate));
        assert_eq!(pos.key_pair_xor(0, 1), None);
    }

    #[test]
    fn correction_keys_cover_hand_counts_and_promoted_rooks() {
        // 持ち駒が 2 枚以上 (桂・飛を含む)、盤上に龍がある局面で、作り直した局面と鍵が一致し、
        // 持ち駒の枚数や龍の位置が変わると対応する鍵が変わる。
        let sfen = "ln1g1k1nl/1+R4g2/p1sppp1pp/2p3p2/9/2P6/PP1PPPPPP/1S5S1/L2GKG2L b RB2NPbs 1";
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        let mut fresh = Position::new();
        fresh.set_sfen(&pos.to_sfen()).unwrap();
        assert_eq!(correction_keys(&pos), correction_keys(&fresh));

        let before = correction_keys(&pos);
        play_usi(&mut pos, "N*5e");
        let after = correction_keys(&pos);
        assert_eq!(before[0], after[0]);
        assert_ne!(before[1], after[1]);
        assert_ne!(before[2], after[2]);
        assert_eq!(before[3], after[3]);

        let before = correction_keys(&pos);
        play_usi(&mut pos, "4a3a");
        play_usi(&mut pos, "8b8a");
        let after = correction_keys(&pos);
        assert_ne!(before[1], after[1]);
        assert_ne!(before[3], after[3]);
        let mut fresh = Position::new();
        fresh.set_sfen(&pos.to_sfen()).unwrap();
        assert_eq!(correction_keys(&pos), correction_keys(&fresh));
    }

    #[test]
    fn key_pairs_skip_spans_with_a_null_move() {
        let mut pos = Position::new();
        pos.set_hirate();
        play_usi(&mut pos, "7g7f");
        play_usi(&mut pos, "3c3d");
        pos.do_null_move();
        play_usi(&mut pos, "2c2d");
        // 0 手前と 1 手前の間は通常の手、1 手前と 2 手前の間が null move。
        assert!(pos.key_pair_xor(0, 1).is_some());
        assert_eq!(pos.key_pair_xor(0, 2), None);
        assert_eq!(pos.key_pair_xor(1, 2), None);
        assert_eq!(pos.key_pair_xor(1, 3), None);
        assert!(pos.key_pair_xor(2, 4).is_some());
    }

    #[test]
    fn mate_moves_keep_rule_state_and_restore_evaluation_state() {
        let mut root = Position::new();
        root.set_sfen("4k4/5p3/5P3/9/9/9/9/9/4K4 b G 1").unwrap();
        let mut regular = root.clone();
        let mut mate = root.clone();
        let mut played = Vec::new();
        for usi in ["4c4b+", "5a4b", "G*4c", "4b4c"] {
            let mv = regular.to_move(Move::from_usi(usi).unwrap()).unwrap();
            assert!(regular.pseudo_legal(mv) && regular.is_legal(mv));
            let gives_check = regular.gives_check(mv);
            regular.do_move(mv, gives_check);
            mate.do_move_for_short_mate(mv, gives_check, true);
            assert_eq!(mate.checkers(), regular.checkers());
            assert_eq!(mate.key(), regular.key());
            mate.prepare_mate_check_info::<true>();
            played.push(mv);
            #[cfg(debug_assertions)]
            assert_eq!(mate.short_mate_depth, played.len());
            assert_eq!(mate.to_sfen(), regular.to_sfen());
            for color in [Color::Black, Color::White] {
                assert_eq!(mate.blockers_for_king(color), regular.blockers_for_king(color));
            }
            let (a, b) = (mate.state(), regular.state());
            assert_eq!(a.hand_snapshot, b.hand_snapshot);
            assert_eq!(a.continuous_check, b.continuous_check);
            assert_eq!(a.check_squares, b.check_squares);
            assert_eq!(mate.repetition_state(17), regular.repetition_state(17));
        }
        for mv in played.into_iter().rev() {
            mate.undo_move_for_mate(mv);
        }
        #[cfg(debug_assertions)]
        mate.debug_assert_no_short_mate_moves();
        assert_eq!(mate.to_sfen(), root.to_sfen());
        assert_eq!(mate.key(), root.key());
        assert_eq!(mate.state_index(), root.state_index());
        assert_eq!(mate.board_effects_dirty, root.board_effects_dirty);
        assert!(mate.board_effects == root.board_effects);
        assert!(mate.long_effects == root.long_effects);
        assert_eq!(mate.piece_list.piece_list_fb(), root.piece_list.piece_list_fb());
        assert_eq!(mate.piece_list.piece_list_fw(), root.piece_list.piece_list_fw());
    }

    #[test]
    fn paused_board_effects_are_rebuilt_on_resume() {
        use crate::movegen::{MoveList, generate_legal_all};

        fn play(pos: &mut Position, usi: &str) -> Move {
            let mut legal = MoveList::new();
            generate_legal_all(pos, &mut legal);
            let mv = *legal.iter().find(|m| m.to_usi() == usi).expect("合法手");
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);
            mv
        }
        let mut pos = Position::new();
        pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
        pos.pause_board_effects(true);
        play(&mut pos, "7g7f");
        play(&mut pos, "3c3d");
        let capture = play(&mut pos, "8h2b+");
        pos.undo_move(capture);
        pos.pause_board_effects(false);
        // 利きを維持しない feature 構成では比べるものが無い
        if Position::should_update_board_effects() {
            let mut fresh = Position::new();
            fresh.set_sfen(&pos.to_sfen()).unwrap();
            assert!(!pos.board_effects_dirty);
            assert!(
                pos.board_effects == fresh.board_effects && pos.long_effects == fresh.long_effects
            );
        }
    }

    fn assert_key_after_move(pos: &mut Position, mv: Move, counts: &mut [[usize; 6]; 2]) {
        use std::cell::Cell;

        struct RecordingPrefetch(Cell<Option<(u64, Color)>>);
        impl TtPrefetch for RecordingPrefetch {
            fn prefetch(&self, key: u64, side_to_move: Color) {
                assert!(self.0.replace(Some((key, side_to_move))).is_none());
            }
        }

        let before = RestoredState::of(pos);
        let next_key = pos.key_after(mv);
        assert_eq!(RestoredState::of(pos), before);
        let us = pos.side_to_move();
        let gives_check = pos.gives_check(mv);
        let captured = pos.piece_on(mv.to());
        let count = &mut counts[us.index()];
        count[0] += 1;
        count[1] += usize::from(mv.is_drop());
        count[2] += usize::from(mv.is_promote());
        count[3] += usize::from(captured.is_some());
        count[4] += usize::from(gives_check);
        count[5] += usize::from(
            captured.is_some() && captured.piece_type() != captured.piece_type().unpromote(),
        );

        let prefetcher = RecordingPrefetch(Cell::new(None));
        pos.do_move_with_prefetch(mv, gives_check, &prefetcher);
        assert_eq!(pos.key(), next_key, "move={mv:?}");
        assert_eq!(prefetcher.0.get(), Some((pos.key(), !us)));
    }

    #[test]
    fn key_after_matches_all_legal_moves_in_fixed_positions() {
        use crate::movegen::{MoveList, generate_legal_all};
        use crate::position::SFEN_HIRATE;
        use crate::position::playout_test_support::{PERFT_MATSURI, PERFT_MIDGAME};

        let mut counts = [[0; 6]; 2];
        for sfen in [SFEN_HIRATE, PERFT_MATSURI, PERFT_MIDGAME] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let initial = RestoredState::of(&pos);
            let mut moves = MoveList::new();
            generate_legal_all(&pos, &mut moves);
            for mv in moves.iter().copied() {
                assert_key_after_move(&mut pos, mv, &mut counts);
                let mut replies = MoveList::new();
                generate_legal_all(&pos, &mut replies);
                for reply in replies.iter().copied() {
                    assert_key_after_move(&mut pos, reply, &mut counts);
                    pos.undo_move(reply);
                }
                pos.undo_move(mv);
                assert_eq!(RestoredState::of(&pos), initial);
            }
        }
        assert!(counts.iter().all(|c| c[..5].iter().all(|&n| n > 0)), "網羅不足: {counts:?}");
        assert!(counts[0][5] + counts[1][5] > 0, "成駒の捕獲が不足: {counts:?}");
    }

    #[test]
    fn key_after_matches_random_legal_playouts() {
        use crate::movegen::{MoveList, generate_legal_all};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const SEED: u64 = 0x77EF_E7C4;
        let mut counts = [[0; 6]; 2];
        for game in 0..40 {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(SEED + game);
            let mut pos = Position::new();
            pos.set_hirate();
            for _ in 0..256 {
                let mut moves = MoveList::new();
                generate_legal_all(&pos, &mut moves);
                if moves.is_empty() {
                    break;
                }
                let mv = moves.at(rng.random_range(0..moves.len()));
                assert_key_after_move(&mut pos, mv, &mut counts);
            }
        }
        assert!(counts[0][0] + counts[1][0] >= 6_000, "検証手数が不足: {counts:?}");
        assert!(counts.iter().flatten().all(|&n| n > 0), "網羅不足: {counts:?}");
        eprintln!("key_after比較 [全手, 打ち, 成り, 駒取り, 王手, 成駒取り]: {counts:?}");
    }

    fn reference_blockers_and_pinners(
        pos: &Position,
        king_color: Color,
        occupied: Bitboard,
        enemy_removed: Bitboard,
    ) -> (Bitboard, Bitboard) {
        let ksq = pos.king_square[king_color.index()];
        let enemy = !king_color;

        let lance_bb = pos.pieces(enemy, PieceType::Lance) & !enemy_removed;
        // 事前計算済みのbishop_horse_bb/rook_dragon_bbを使用
        let bishop_bb = (pos.bishop_horse_bb & pos.by_color[enemy.index()]) & !enemy_removed;
        let rook_bb = (pos.rook_dragon_bb & pos.by_color[enemy.index()]) & !enemy_removed;

        let snipers = (lance_effect(king_color, ksq, Bitboard::EMPTY) & lance_bb)
            | (bishop_effect(ksq, Bitboard::EMPTY) & bishop_bb)
            | (rook_effect(ksq, Bitboard::EMPTY) & rook_bb);

        let mut blockers = Bitboard::EMPTY;
        let mut pinners = Bitboard::EMPTY;
        // sniper自身をoccupiedから除外して、一直線上に複数sniperがある場合
        // （例: 王-歩-飛-飛）でも遠い方のsniperのblocker/pinnerを正しく認識する
        let occ_without_snipers = occupied & !snipers;
        for sniper_sq in snipers.iter() {
            let between = crate::bitboard::between_bb(ksq, sniper_sq) & occ_without_snipers;
            if between.is_empty() || between.more_than_one() {
                continue;
            }

            // blockerが自駒のときのみpin対象
            if (between & pos.pieces_c(enemy)).is_empty() {
                blockers |= between;
                pinners.set(sniper_sq);
            } else {
                blockers |= between;
            }
        }

        (blockers, pinners)
    }

    /// pinは参照実装、王手升は各駒種の利き関数で盤面から再計算する。
    fn recompute_reference_check_info(pos: &mut Position) {
        for color in [Color::Black, Color::White] {
            let (blockers, pinners) =
                reference_blockers_and_pinners(pos, color, pos.occupied(), Bitboard::EMPTY);
            let st = pos.cur_state_mut();
            st.blockers_for_king[color.index()] = blockers;
            st.pinners[color.index()] = pinners;
        }
        let them = !pos.side_to_move;
        let ksq = pos.king_square(them);
        let occupied = pos.occupied();
        let st = pos.cur_state_mut();
        st.check_squares[CS_IDX_PAWN] = pawn_effect(them, ksq);
        st.check_squares[CS_IDX_LANCE] = lance_effect(them, ksq, occupied);
        st.check_squares[CS_IDX_KNIGHT] = knight_effect(them, ksq);
        st.check_squares[CS_IDX_SILVER] = silver_effect(them, ksq);
        st.check_squares[CS_IDX_BISHOP] = bishop_effect(ksq, occupied);
        st.check_squares[CS_IDX_ROOK] = rook_effect(ksq, occupied);
        st.check_squares[CS_IDX_GOLD] = gold_effect(them, ksq);
        st.check_squares[CS_IDX_HORSE] = horse_effect(ksq, occupied);
        st.check_squares[CS_IDX_DRAGON] = dragon_effect(ksq, occupied);
    }

    // 実際の駒配置と異なる占有も渡し、仮想的な移動・駒打ちでの利きを確認する。
    fn for_each_attackers_occ_case(mut check: impl FnMut(&Position, Square, Bitboard)) {
        use crate::position::playout_test_support::{PERFT_MATSURI, PERFT_MIDGAME, RandomPlayout};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const SEED: u64 = 0xA77A_CCE2_50CC;
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(SEED);
        let mut check_position = |pos: &Position| {
            for sq_index in 0..Square::NUM {
                let sq = Square::from_u8(sq_index as u8).unwrap();
                let occupied = pos.occupied();
                let random = Bitboard::new(rng.random(), rng.random()) & Bitboard::ALL;
                let from = Square::from_u8(rng.random_range(0..81)).unwrap();
                for occ in [
                    Bitboard::EMPTY,
                    Bitboard::ALL,
                    occupied,
                    occupied ^ Bitboard::from_square(from),
                    occupied | Bitboard::from_square(sq),
                    random,
                    random & !Bitboard::from_square(sq),
                    random | Bitboard::from_square(sq),
                ] {
                    check(pos, sq, occ);
                }
            }
        };
        for index in 0..8 {
            let mut playout = RandomPlayout::new(SEED, index);
            for ply in 0..=128 {
                if ply % 16 == 0 {
                    check_position(&playout.pos);
                }
                if ply < 128 && playout.step().is_none() {
                    break;
                }
            }
        }

        // と金・馬・龍の利きはランダムプレイアウトでの出現に依存せず検証する。
        for sfen in [PERFT_MATSURI, PERFT_MIDGAME] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            check_position(&pos);
        }
    }

    // 合成 Bitboard に依存せず、各駒の移動元から利きを列挙する参照実装。
    fn attackers_to_occ_reference(pos: &Position, sq: Square, occupied: Bitboard) -> Bitboard {
        let mut attackers = Bitboard::EMPTY;
        for from in pos.occupied().iter() {
            let pc = pos.piece_on(from);
            let effect = match pc.piece_type() {
                PieceType::Lance => lance_effect(pc.color(), from, occupied),
                PieceType::Bishop => bishop_effect(from, occupied),
                PieceType::Rook => rook_effect(from, occupied),
                PieceType::Horse => horse_effect(from, occupied),
                PieceType::Dragon => dragon_effect(from, occupied),
                pt => crate::bitboard::piece_effect(pt, pc.color(), from),
            };
            if effect.contains(sq) {
                attackers |= Bitboard::from_square(from);
            }
        }
        attackers
    }

    #[test]
    fn attackers_to_occ_parts_matches_reference_randomized() {
        for_each_attackers_occ_case(|pos, sq, occ| {
            let expected = attackers_to_occ_reference(pos, sq, occ);
            assert_eq!(
                pos.attackers_to_occ_parts(occ.p0(), occ.p1(), sq),
                expected,
                "sq={sq:?} occ={occ:?} sfen={}",
                pos.to_sfen()
            );
            assert_eq!(pos.attackers_to_occ(sq, occ), expected);
        });
    }

    #[test]
    fn attackers_to_color_occ_matches_two_colors_randomized() {
        for_each_attackers_occ_case(|pos, sq, occ| {
            for us in [Color::Black, Color::White] {
                assert_eq!(
                    pos.attackers_to_color_occ(us, sq, occ),
                    pos.attackers_to_occ(sq, occ) & pos.pieces_c(us),
                    "us={us:?} sq={sq:?} occ={occ:?} sfen={}",
                    pos.to_sfen()
                );
            }
        });
    }

    #[test]
    fn reserve_move_history_keeps_state_and_storage_while_playing() {
        use crate::movegen::{MoveList, generate_legal};

        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .unwrap();
        let before = (pos.to_sfen(), pos.key(), pos.state_index());
        pos.try_reserve_move_history(4).unwrap();
        assert_eq!((pos.to_sfen(), pos.key(), pos.state_index()), before);
        let storage = pos.state_stack.as_ptr();
        let mut played = Vec::new();
        for usi in ["7g7f", "3c3d", "2g2f", "8c8d"] {
            let mut legal = MoveList::new();
            generate_legal(&pos, &mut legal);
            let mv = *legal.iter().find(|m| m.to_usi() == usi).unwrap();
            let check = pos.gives_check(mv);
            pos.do_move(mv, check);
            played.push(mv);
            assert_eq!(pos.state_stack.as_ptr(), storage);
        }
        for mv in played.into_iter().rev() {
            pos.undo_move(mv);
        }
        assert_eq!((pos.to_sfen(), pos.key(), pos.state_index()), before);
        pos.try_reserve_move_history(2).unwrap();
        assert_eq!(pos.state_stack.as_ptr(), storage);
        assert!(pos.try_reserve_move_history(usize::MAX).is_err());
        assert_eq!((pos.to_sfen(), pos.key(), pos.state_index()), before);
    }

    #[test]
    fn test_position_new() {
        let pos = Position::new();
        assert_eq!(pos.side_to_move(), Color::Black);
        assert_eq!(pos.game_ply(), 0);
        assert!(pos.occupied().is_empty());
    }

    #[test]
    fn test_put_and_remove_piece() {
        let mut pos = Position::new();
        let sq = Square::new(File::File5, Rank::Rank5);

        pos.put_piece(Piece::B_PAWN, sq);
        assert_eq!(pos.piece_on(sq), Piece::B_PAWN);
        assert!(pos.pieces(Color::Black, PieceType::Pawn).contains(sq));

        pos.remove_piece(sq);
        assert_eq!(pos.piece_on(sq), Piece::NONE);
        assert!(!pos.pieces(Color::Black, PieceType::Pawn).contains(sq));
    }

    #[test]
    fn test_blockers_pinners_after_moves_match_reference() {
        // 配置: 先手玉5九, 後手玉1一, 後手飛5六, 先手金5八（玉を遮る）, 先手桂1三（玉筋外）
        let mut pos = Position::new();
        let bk = Square::new(File::File5, Rank::Rank9);
        let wk = Square::new(File::File1, Rank::Rank1);
        let rook = Square::new(File::File5, Rank::Rank6);
        let blocker = Square::new(File::File5, Rank::Rank8);
        let knight = Square::new(File::File1, Rank::Rank3);

        pos.put_piece(Piece::B_KING, bk);
        pos.king_square[Color::Black.index()] = bk;
        pos.put_piece(Piece::W_KING, wk);
        pos.king_square[Color::White.index()] = wk;
        pos.put_piece(Piece::W_ROOK, rook);
        pos.put_piece(Piece::B_GOLD, blocker);
        pos.put_piece(Piece::B_KNIGHT, knight);
        pos.init_piece_list();

        pos.set_check_info::<false>();

        let prev_blockers = pos.blockers_for_king(Color::Black);
        let prev_pinners = pos.cur_state().pinners[Color::Black.index()];

        // 玉筋とは無関係の桂を動かしてもblockers/pinnersは変わらない
        // 先手番で先手の桂を動かす（後手玉1一には王手にならない）
        let mv_offline = Move::new_move(knight, Square::new(File::File1, Rank::Rank2), false);
        let gives_check = pos.gives_check(mv_offline);
        pos.do_move(mv_offline, gives_check);
        assert_eq!(pos.blockers_for_king(Color::Black), prev_blockers);
        assert_eq!(pos.cur_state().pinners[Color::Black.index()], prev_pinners);

        // 金を筋から外すとblockers/pinnersが更新される（再計算と一致）
        // 手番を戻して先手が金を動かす（王手ではない）
        pos.side_to_move = Color::Black;
        pos.set_check_info::<false>();
        let mv_unblock = Move::new_move(blocker, Square::new(File::File6, Rank::Rank8), false);
        let gives_check = pos.gives_check(mv_unblock);
        pos.do_move(mv_unblock, gives_check);
        let (blockers_full, pinners_full) =
            reference_blockers_and_pinners(&pos, Color::Black, pos.occupied(), Bitboard::EMPTY);
        assert_eq!(pos.blockers_for_king(Color::Black), blockers_full);
        assert_eq!(pos.cur_state().pinners[Color::Black.index()], pinners_full);

        // 捕獲で遮断駒を除去した場合の開き王手も検出される
        // 先手の飛車 1一, 後手玉 1九, 先手金 1七（遮断駒）, 後手歩 2七 を1七の金で取って開き王手になるケース
        let mut pos = Position::new();
        let wk = Square::new(File::File1, Rank::Rank9);
        let br = Square::new(File::File1, Rank::Rank1);
        let b_blocker = Square::new(File::File1, Rank::Rank7);
        let w_target = Square::new(File::File2, Rank::Rank7);
        let bk = Square::new(File::File5, Rank::Rank9); // 先手玉はどこでもよい
        pos.put_piece(Piece::W_KING, wk);
        pos.king_square[Color::White.index()] = wk;
        pos.put_piece(Piece::B_KING, bk);
        pos.king_square[Color::Black.index()] = bk;
        pos.put_piece(Piece::B_ROOK, br);
        pos.put_piece(Piece::B_GOLD, b_blocker);
        pos.put_piece(Piece::W_PAWN, w_target);
        pos.init_piece_list();
        pos.side_to_move = Color::Black;
        pos.set_check_info::<false>();

        // 金で歩を取る（開き王手）
        let mv_capture = Move::new_move(b_blocker, w_target, false);
        // 開き王手になるため gives_check は true であるべき
        // blockers_for_king(White) に金(1七)が含まれていることを確認
        assert!(
            pos.blockers_for_king(Color::White).contains(b_blocker),
            "Gold at 1七 should be a blocker for White king"
        );
        let gives_check = pos.gives_check(mv_capture);
        assert!(gives_check, "Move should give check (discovered check)");
        pos.do_move(mv_capture, gives_check);
        // checkersに飛車が含まれていれば開き王手が検出されている
        assert!(pos.cur_state().checkers.contains(br));

        // 玉を動かした場合の blockers/pinners 再計算をテスト（別の局面で）
        // 先手玉5九、後手玉1一、後手飛5六（先手玉をpinする配置）
        let mut pos = Position::new();
        let bk = Square::new(File::File5, Rank::Rank9);
        let wk = Square::new(File::File1, Rank::Rank1);
        let wr = Square::new(File::File5, Rank::Rank6);
        pos.put_piece(Piece::B_KING, bk);
        pos.king_square[Color::Black.index()] = bk;
        pos.put_piece(Piece::W_KING, wk);
        pos.king_square[Color::White.index()] = wk;
        pos.put_piece(Piece::W_ROOK, wr);
        pos.init_piece_list();
        pos.side_to_move = Color::Black;
        pos.set_check_info::<false>();

        // 先手玉を横に動かす（後手玉への王手ではない）
        let king_from = bk;
        let king_to = Square::new(File::File6, Rank::Rank9);
        let king_move = Move::new_move(king_from, king_to, false);
        let gives_check = pos.gives_check(king_move);
        assert!(!gives_check, "King move should not give check");
        pos.do_move(king_move, gives_check);
        let (blockers_full, pinners_full) =
            reference_blockers_and_pinners(&pos, Color::Black, pos.occupied(), Bitboard::EMPTY);
        assert_eq!(pos.blockers_for_king(Color::Black), blockers_full);
        assert_eq!(pos.cur_state().pinners[Color::Black.index()], pinners_full);
    }

    #[test]
    fn test_pieces_by_type_set() {
        let mut pos = Position::new();
        let gold_bb = Square::new(File::File5, Rank::Rank5);
        let pro_sq = Square::new(File::File4, Rank::Rank4);
        let dragon_sq = Square::new(File::File9, Rank::Rank9);

        pos.put_piece(Piece::B_GOLD, gold_bb);
        pos.put_piece(Piece::B_PRO_PAWN, pro_sq);
        pos.put_piece(Piece::W_DRAGON, dragon_sq);

        let gold_like = pos.pieces_c_by_types(Color::Black, PieceTypeSet::golds());
        assert!(gold_like.contains(gold_bb));
        assert!(gold_like.contains(pro_sq));
        assert!(!gold_like.contains(dragon_sq));

        let sliders = pos.pieces_by_types(PieceTypeSet::rook_dragon());
        assert!(sliders.contains(dragon_sq));
        assert!(!sliders.contains(gold_bb));

        let all_black = pos.pieces_c_by_types(Color::Black, PieceTypeSet::ALL);
        assert_eq!(all_black.count(), 2);
    }

    #[test]
    fn test_pinned_pieces_excluding_removes_pinner_itself() {
        // 回帰テスト:
        // avoid升(移動元)がpinner候補そのものである場合、
        // occupiedだけでなくpinner候補集合からも除外される必要がある。
        let mut pos = Position::new();
        let ksq = Square::new(File::File5, Rank::Rank9);
        let pinner_sq = Square::new(File::File5, Rank::Rank1);
        let blocker_sq = Square::new(File::File5, Rank::Rank5);
        pos.put_piece(Piece::B_KING, ksq);
        pos.put_piece(Piece::W_ROOK, pinner_sq);
        pos.put_piece(Piece::B_GOLD, blocker_sq);
        pos.king_square[Color::Black.index()] = ksq;
        pos.king_square[Color::White.index()] = Square::new(File::File1, Rank::Rank1);

        let pinned_normal = pos.pinned_pieces_excluding(Color::Black, Square::SQ_11);
        assert!(pinned_normal.contains(blocker_sq));

        let pinned_without_pinner = pos.pinned_pieces_excluding(Color::Black, pinner_sq);
        assert!(pinned_without_pinner.is_empty(), "avoidがpinner自身のときpinは消える必要がある");
    }

    #[test]
    fn test_attackers_to_pawn() {
        let mut pos = Position::new();
        // 5五に先手歩
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let sq54 = Square::new(File::File5, Rank::Rank4);
        pos.put_piece(Piece::B_PAWN, sq55);

        // 5四への利き
        let attackers = pos.attackers_to(sq54);
        assert!(attackers.contains(sq55));
    }

    #[test]
    fn test_do_move_drop() {
        let mut pos = Position::new();
        // 玉を配置
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 先手に歩を持たせる
        pos.hand[Color::Black.index()] = pos.hand[Color::Black.index()].add(PieceType::Pawn);
        pos.init_piece_list();

        // 5五歩打ち
        let to = Square::new(File::File5, Rank::Rank5);
        let m = Move::new_drop(PieceType::Pawn, to);

        pos.do_move(m, false);

        assert_eq!(pos.piece_on(to), Piece::B_PAWN);
        assert_eq!(pos.side_to_move(), Color::White);
        assert!(!pos.hand(Color::Black).has(PieceType::Pawn));

        pos.undo_move(m);

        assert_eq!(pos.piece_on(to), Piece::NONE);
        assert_eq!(pos.side_to_move(), Color::Black);
        assert!(pos.hand(Color::Black).has(PieceType::Pawn));
    }

    #[test]
    fn test_do_move_normal() {
        let mut pos = Position::new();
        // 7七に先手歩、玉を配置
        let sq77 = Square::new(File::File7, Rank::Rank7);
        let sq76 = Square::new(File::File7, Rank::Rank6);
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);

        pos.put_piece(Piece::B_PAWN, sq77);
        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;
        pos.init_piece_list();

        // 7六歩
        let m = Move::new_move(sq77, sq76, false);

        pos.do_move(m, false);

        assert_eq!(pos.piece_on(sq77), Piece::NONE);
        assert_eq!(pos.piece_on(sq76), Piece::B_PAWN);
        assert_eq!(pos.side_to_move(), Color::White);

        pos.undo_move(m);

        assert_eq!(pos.piece_on(sq77), Piece::B_PAWN);
        assert_eq!(pos.piece_on(sq76), Piece::NONE);
        assert_eq!(pos.side_to_move(), Color::Black);
    }

    #[test]
    fn repetition_back_to_sfen_root_with_pieces_in_hand_is_a_draw() {
        // 手番側が持ち駒を持つ SFEN から始め、開始局面へ戻る。持ち駒は変わっていないので、
        // 優等局面 (Superior) ではなく通常の千日手 (Draw) になる。
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b P 1").unwrap();
        for mv_str in ["5i5h", "5a5b", "5h5i", "5b5a"] {
            let mv = Move::from_usi(mv_str).unwrap();
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);
        }
        // repetition_state は rep < ply の反復だけを返すので、4 手前の反復を含む十分大きな ply を渡す。
        assert_eq!(pos.repetition_state(16), RepetitionState::Draw);
    }

    fn assert_repetition_after_pawn_transfer(
        sfen: &str,
        moves: &[&str],
        pawns_in_hand: u32,
        expected: RepetitionState,
    ) {
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        let side = pos.side_to_move();
        let board = pos.board;
        let board_key = pos.state().board_key;
        assert_eq!(pos.hand(side).count(PieceType::Pawn), 1 - pawns_in_hand);
        assert_eq!(pos.repetition_state(16), RepetitionState::None);

        for mv_str in moves {
            let mv = Move::from_usi(mv_str).unwrap();
            assert!(pos.is_legal(mv), "{sfen}: {mv_str}");
            pos.do_move(mv, pos.gives_check(mv));
        }

        // 盤面と手番は開始局面に戻り、歩1枚の所有者だけが変わる。
        assert_eq!(pos.board, board);
        assert_eq!(pos.state().board_key, board_key);
        assert_eq!(pos.side_to_move(), side);
        assert_eq!(pos.hand(side).count(PieceType::Pawn), pawns_in_hand);
        assert_eq!(pos.hand(!side).count(PieceType::Pawn), 1 - pawns_in_hand);
        // 優劣は現在の手番側から見た持ち駒の増減で決まる。
        assert_eq!(pos.repetition_state(16), expected);
    }

    #[test]
    fn repetition_detects_inferior_for_black() {
        assert_repetition_after_pawn_transfer(
            "4k4/9/9/9/9/9/9/9/4K4 b P 1",
            &["P*5b", "5a5b", "5i5h", "5b4a", "5h5i", "4a5a"],
            0,
            RepetitionState::Inferior,
        );
    }

    #[test]
    fn repetition_detects_inferior_for_white() {
        assert_repetition_after_pawn_transfer(
            "4k4/9/9/9/9/9/9/9/4K4 w p 1",
            &["P*5h", "5i5h", "5a5b", "5h6i", "5b5a", "6i5i"],
            0,
            RepetitionState::Inferior,
        );
    }

    #[test]
    fn repetition_detects_superior_for_black() {
        assert_repetition_after_pawn_transfer(
            "4k4/9/9/9/9/9/9/9/4K4 b p 1",
            &[
                "5i5h", "P*5g", "5h5g", "5a5b", "5g5h", "5b4a", "5h5i", "4a5a",
            ],
            1,
            RepetitionState::Superior,
        );
    }

    #[test]
    fn repetition_detects_superior_for_white() {
        assert_repetition_after_pawn_transfer(
            "4k4/9/9/9/9/9/9/9/4K4 w P 1",
            &[
                "5a5b", "P*5c", "5b5c", "5i5h", "5c5b", "5h6i", "5b5a", "6i5i",
            ],
            1,
            RepetitionState::Superior,
        );
    }

    #[test]
    fn repetition_tags_match_every_ancestor_within_range() {
        for dist in (4..=16).step_by(2) {
            for tag in 0..=255u64 {
                let key = tag << 56 | 0x1234;
                // 他のバイトは tag と異なる値で埋める。
                let shift = (dist / 2 - 1) * 8;
                let others = 0x0101_0101_0101_0101 * (tag ^ 0xff);
                let tags = others & !(0xff << shift) | tag << shift;
                assert!(may_match_repetition_tags(tags, key), "dist={dist} tag={tag:#x}");
                assert!(!may_match_repetition_tags(others, key), "tag={tag:#x}");
            }
        }
    }

    /// 玉の往復に null move とパスと戻しを混ぜ、反復の情報が履歴の総当たりと一致することを見る。
    #[test]
    fn repetition_info_matches_full_history_scan() {
        use crate::movegen::{MoveList, generate_legal_all};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        fn expected(pos: &Position) -> (i32, i32, RepetitionState) {
            let st = pos.cur_state();
            let side = pos.side_to_move();
            let limit = st.plies_from_null.min(16).min(pos.state_idx as i32);
            for dist in (4..=limit).step_by(2) {
                let prev = &pos.state_stack[pos.state_idx - dist as usize];
                if prev.board_key != st.board_key {
                    continue;
                }
                if prev.hand_snapshot == st.hand_snapshot {
                    let times = prev.repetition_times + 1;
                    let mut kind = if dist <= st.continuous_check[side.index()] {
                        RepetitionState::Lose
                    } else if dist <= st.continuous_check[(!side).index()] {
                        RepetitionState::Win
                    } else {
                        RepetitionState::Draw
                    };
                    if prev.repetition_times > 0 && prev.repetition_type != kind {
                        kind = RepetitionState::Draw;
                    }
                    return (if times >= 3 { -dist } else { dist }, times, kind);
                }
                if st.hand_snapshot.is_superior_or_equal(prev.hand_snapshot) {
                    return (dist, 0, RepetitionState::Superior);
                }
                if prev.hand_snapshot.is_superior_or_equal(st.hand_snapshot) {
                    return (dist, 0, RepetitionState::Inferior);
                }
            }
            (0, 0, RepetitionState::None)
        }

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(1);
        let mut found = 0;
        for sfen in ["4k4/9/9/9/9/9/9/9/4K4 b - 1", "k8/9/9/9/9/9/9/9/K7R w - 1"] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            pos.set_pass_rights_enabled(true);
            pos.set_pass_rights_pair(15, 15);
            let mut undo: Vec<Move> = Vec::new();
            for _ in 0..20_000 {
                let choice = rng.random_range(0..20);
                if choice < 4 || undo.len() > 60 {
                    match undo.pop() {
                        Some(Move::NULL) => pos.undo_null_move(),
                        Some(Move::PASS) => pos.undo_pass_move(),
                        Some(mv) => pos.undo_move(mv),
                        None => {}
                    }
                    continue;
                }
                if choice == 4 && !pos.in_check() {
                    pos.do_null_move();
                    undo.push(Move::NULL);
                    continue;
                }
                if choice == 5 && pos.can_pass() {
                    pos.do_pass_move();
                    undo.push(Move::PASS);
                } else {
                    let mut list = MoveList::new();
                    generate_legal_all(&pos, &mut list);
                    if list.is_empty() {
                        continue;
                    }
                    let mv = list.at(rng.random_range(0..list.len()));
                    if mv.is_pass() {
                        continue;
                    }
                    pos.do_move(mv, pos.gives_check(mv));
                    undo.push(mv);
                }
                let st = pos.cur_state();
                let actual = (st.repetition, st.repetition_times, st.repetition_type);
                assert_eq!(actual, expected(&pos), "{}", pos.to_sfen());
                found += usize::from(st.repetition != 0);
            }
        }
        assert!(found > 100, "found={found}");
    }

    #[test]
    fn test_repetition_info_survives_state_slot_reuse() {
        let mut pos = Position::new();
        pos.set_hirate();

        let cycle = [
            Move::new_move(
                Square::new(File::File5, Rank::Rank9),
                Square::new(File::File5, Rank::Rank8),
                false,
            ),
            Move::new_move(
                Square::new(File::File5, Rank::Rank1),
                Square::new(File::File5, Rank::Rank2),
                false,
            ),
            Move::new_move(
                Square::new(File::File5, Rank::Rank8),
                Square::new(File::File5, Rank::Rank9),
                false,
            ),
            Move::new_move(
                Square::new(File::File5, Rank::Rank2),
                Square::new(File::File5, Rank::Rank1),
                false,
            ),
        ];

        for expected_times in 1..=3 {
            for mv in cycle {
                assert!(pos.is_legal(mv));
                let gives_check = pos.gives_check(mv);
                assert!(!gives_check);
                pos.do_move(mv, gives_check);
            }
            assert_eq!(pos.cur_state().repetition_times, expected_times);
            assert_eq!(pos.cur_state().repetition_type, RepetitionState::Draw);
            assert_eq!(pos.cur_state().repetition, if expected_times >= 3 { -4 } else { 4 });
        }
        assert_eq!(pos.repetition_state(0), RepetitionState::Draw);

        // 直前cycleをundoし、別手順で古いstate slotを異なる内容に上書きしてから
        // 同じdepthへ指し直しても繰り返し情報が変わらないことを確認する。
        for mv in cycle.into_iter().rev() {
            pos.undo_move(mv);
        }
        assert_eq!(pos.cur_state().repetition_times, 2);
        let alt_line = [
            Move::new_move(
                Square::new(File::File4, Rank::Rank9),
                Square::new(File::File4, Rank::Rank8),
                false,
            ),
            Move::new_move(
                Square::new(File::File4, Rank::Rank1),
                Square::new(File::File4, Rank::Rank2),
                false,
            ),
            Move::new_move(
                Square::new(File::File4, Rank::Rank8),
                Square::new(File::File4, Rank::Rank9),
                false,
            ),
            Move::new_move(
                Square::new(File::File4, Rank::Rank2),
                Square::new(File::File4, Rank::Rank1),
                false,
            ),
        ];
        for mv in alt_line {
            assert!(pos.is_legal(mv));
            let gives_check = pos.gives_check(mv);
            assert!(!gives_check);
            pos.do_move(mv, gives_check);
        }
        for mv in alt_line.into_iter().rev() {
            pos.undo_move(mv);
        }
        for mv in cycle {
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);
        }
        assert_eq!(pos.cur_state().repetition_times, 3);
        assert_eq!(pos.cur_state().repetition, -4);
        assert_eq!(pos.cur_state().repetition_type, RepetitionState::Draw);

        // さらに1周指し、上書き再利用したslotが繰り返し走査の比較対象に入る
        // 深さでも正しく数えられることを確認する。
        for mv in cycle {
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);
        }
        assert_eq!(pos.cur_state().repetition_times, 4);
        assert_eq!(pos.cur_state().repetition, -4);
        assert_eq!(pos.cur_state().repetition_type, RepetitionState::Draw);
    }

    #[test]
    fn test_do_move_capture() {
        let mut pos = Position::new();
        // 7六に先手歩、7五に後手歩、玉を配置
        let sq76 = Square::new(File::File7, Rank::Rank6);
        let sq75 = Square::new(File::File7, Rank::Rank5);
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);

        pos.put_piece(Piece::B_PAWN, sq76);
        pos.put_piece(Piece::W_PAWN, sq75);
        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;
        pos.init_piece_list();

        // 7五歩（取る）
        let m = Move::new_move(sq76, sq75, false);

        pos.do_move(m, false);

        assert_eq!(pos.piece_on(sq76), Piece::NONE);
        assert_eq!(pos.piece_on(sq75), Piece::B_PAWN);
        assert!(pos.hand(Color::Black).has(PieceType::Pawn));
        assert_eq!(pos.side_to_move(), Color::White);

        pos.undo_move(m);

        assert_eq!(pos.piece_on(sq76), Piece::B_PAWN);
        assert_eq!(pos.piece_on(sq75), Piece::W_PAWN);
        assert!(!pos.hand(Color::Black).has(PieceType::Pawn));
        assert_eq!(pos.side_to_move(), Color::Black);
    }

    #[test]
    fn test_do_move_promote() {
        let mut pos = Position::new();
        // 2三に先手歩、玉を配置
        let sq23 = Square::new(File::File2, Rank::Rank3);
        let sq22 = Square::new(File::File2, Rank::Rank2);
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);

        pos.put_piece(Piece::B_PAWN, sq23);
        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;
        pos.init_piece_list();

        // 2二歩成
        let m = Move::new_move(sq23, sq22, true);

        pos.do_move(m, false);

        assert_eq!(pos.piece_on(sq23), Piece::NONE);
        assert_eq!(pos.piece_on(sq22), Piece::B_PRO_PAWN);

        pos.undo_move(m);

        assert_eq!(pos.piece_on(sq23), Piece::B_PAWN);
        assert_eq!(pos.piece_on(sq22), Piece::NONE);
    }

    /// 自己対局中に発生した王手見落としによるpanicを再現し、checkersが正しく更新されることを確認する。
    #[test]
    fn test_checkers_matches_attackers_after_moves() {
        let mut pos = Position::new();
        pos.set_hirate();

        // byoyomi 3000ms の自己対局ログより抽出（最後の timeout は除外）。
        let moves = [
            "7g7f", "4a3b", "1g1f", "5a5b", "4g4f", "3c3d", "6g6f", "1c1d", "5i4h", "9c9d", "4h4g",
            "4c4d", "2h3h", "9a9c", "1i1g", "3a4b", "3h7h", "5c5d", "5g5f", "6c6d", "7h1h", "8b6b",
            "1h5h", "6d6e", "6f6e", "6b6e", "5h6h", "P*6g", "6h4h", "4d4e", "8h2b+", "3b2b",
            "B*7g", "4e4f",
        ];

        for (idx, mv_str) in moves.iter().enumerate() {
            let mv = Move::from_usi(mv_str).unwrap_or_else(|| panic!("invalid move: {mv_str}"));
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);

            let king_sq = pos.king_square(pos.side_to_move());
            let expected_checkers = pos.attackers_to_c(king_sq, !pos.side_to_move());

            assert_eq!(
                pos.checkers(),
                expected_checkers,
                "checkers mismatch at ply {} after move {} in sfen {}",
                idx + 1,
                mv_str,
                pos.to_sfen()
            );
        }
    }

    #[test]
    fn test_do_move_sets_checkers_with_gives_check() {
        let mut pos = Position::new();
        // 玉と持ち駒だけの簡単な局面を作り、王手になる手を指す。
        let b_king = Square::new(File::File5, Rank::Rank9);
        let w_king = Square::new(File::File5, Rank::Rank1);
        pos.put_piece(Piece::B_KING, b_king);
        pos.put_piece(Piece::W_KING, w_king);
        pos.king_square[Color::Black.index()] = b_king;
        pos.king_square[Color::White.index()] = w_king;
        pos.hand[Color::Black.index()] = pos.hand[Color::Black.index()].add(PieceType::Gold);
        pos.init_piece_list();
        // check_squares の更新（gives_check() が正しく動作するために必要）
        pos.set_check_info::<false>();

        let drop_sq = Square::from_usi("4a").unwrap();
        let mv = Move::new_drop(PieceType::Gold, drop_sq);

        // gives_check() が正しく王手を検出することを確認
        let gives_check = pos.gives_check(mv);
        assert!(gives_check, "gives_check should detect the check");

        // do_move に正しい gives_check を渡して、checkers が正しく設定されることを確認
        pos.do_move(mv, gives_check);
        let expected_checkers = pos.attackers_to_c(pos.king_square(Color::White), Color::Black);
        assert!(!expected_checkers.is_empty(), "drop should give check");
        assert_eq!(pos.checkers(), expected_checkers);
        assert_eq!(pos.state().continuous_check[Color::Black.index()], 2);
        assert_eq!(pos.state().continuous_check[Color::White.index()], 0);
        assert_eq!(pos.side_to_move(), Color::White);
    }

    /// パニック再現SFENで敵玉取りや自殺手が非合法になることを確認
    #[test]
    fn panic_position_disallows_king_capture() {
        let sfen = "ln2k1+L1+R/2s2s3/p1pl1p3/1+r2p1p1p/9/4B4/5PPPP/4Gg3/2+b2GKNL w S2NPgs7p 107";
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();

        // 白手番で「4h3i」（敵玉取り）は非合法
        let capture_king = Move::from_usi("4h3i").unwrap();
        assert!(!pos.is_legal(capture_king));

        // 黒手番で玉を3h→3iに動かす手（敵の利きに飛び込む）は非合法
        let mut pos_black = Position::new();
        pos_black.set_sfen(sfen).unwrap();
        pos_black.side_to_move = Color::Black;
        let b_king = pos_black.king_square(Color::Black);
        pos_black.remove_piece(b_king);
        let king_from = Square::from_usi("3h").unwrap();
        let king_to = Square::from_usi("3i").unwrap();
        pos_black.put_piece(Piece::B_KING, king_from);
        pos_black.king_square[Color::Black.index()] = king_from;
        pos_black.set_check_info::<false>();
        let king_move = Move::new_move(king_from, king_to, false);
        assert!(!pos_black.is_legal(king_move));
    }

    /// to_move が成れない駒（金）に成りフラグが立っている不正な指し手を弾くことを確認
    #[test]
    fn test_to_move_rejects_invalid_promote_flag_for_gold() {
        let mut pos = Position::new();
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let sq58 = Square::new(File::File5, Rank::Rank8);
        let sq57 = Square::new(File::File5, Rank::Rank7);

        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.put_piece(Piece::B_GOLD, sq58);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 金は成れないが、成りフラグを立てた不正な指し手を作成（ハッシュ衝突を模擬）
        let invalid_move = Move::new_move(sq58, sq57, true);
        assert!(invalid_move.is_promote(), "テスト用の指し手は成りフラグが立っている必要がある");

        // to_move は不正な成りフラグを持つ指し手を None で弾く
        assert_eq!(
            pos.to_move(invalid_move),
            None,
            "成れない駒（金）の成りフラグ付き指し手は弾かれるべき"
        );
    }

    /// to_move が成れない駒（玉）に成りフラグが立っている不正な指し手を弾くことを確認
    #[test]
    fn test_to_move_rejects_invalid_promote_flag_for_king() {
        let mut pos = Position::new();
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let sq58 = Square::new(File::File5, Rank::Rank8);

        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 玉は成れないが、成りフラグを立てた不正な指し手を作成
        let invalid_move = Move::new_move(sq59, sq58, true);

        assert_eq!(
            pos.to_move(invalid_move),
            None,
            "成れない駒（玉）の成りフラグ付き指し手は弾かれるべき"
        );
    }

    /// to_move が既に成っている駒（と金）に成りフラグが立っている不正な指し手を弾くことを確認
    #[test]
    fn test_to_move_rejects_invalid_promote_flag_for_promoted_piece() {
        let mut pos = Position::new();
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let sq54 = Square::new(File::File5, Rank::Rank4);

        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.put_piece(Piece::B_PRO_PAWN, sq55); // と金
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // と金は既に成っているので成れないが、成りフラグを立てた不正な指し手を作成
        let invalid_move = Move::new_move(sq55, sq54, true);

        assert_eq!(
            pos.to_move(invalid_move),
            None,
            "既に成っている駒（と金）の成りフラグ付き指し手は弾かれるべき"
        );
    }

    /// to_move が正常な成り（歩成）を受け入れることを確認
    #[test]
    fn test_to_move_accepts_valid_pawn_promotion() {
        let mut pos = Position::new();
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let sq23 = Square::new(File::File2, Rank::Rank3);
        let sq22 = Square::new(File::File2, Rank::Rank2);

        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.put_piece(Piece::B_PAWN, sq23);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 歩は成れるので、成りフラグを立てた正常な指し手
        let valid_move = Move::new_move(sq23, sq22, true);

        let result = pos.to_move(valid_move);
        assert!(result.is_some(), "成れる駒（歩）の成りは受け入れられるべき");

        // 返された指し手には駒情報（と金）が付加されている
        let mv = result.unwrap();
        assert_eq!(
            mv.moved_piece_after(),
            Piece::B_PRO_PAWN,
            "成りの場合、moved_piece_after はと金であるべき"
        );
    }

    /// to_move が正常な不成（歩不成）を受け入れることを確認
    #[test]
    fn test_to_move_accepts_valid_pawn_no_promotion() {
        let mut pos = Position::new();
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);
        let sq24 = Square::new(File::File2, Rank::Rank4);
        let sq23 = Square::new(File::File2, Rank::Rank3);

        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.put_piece(Piece::B_PAWN, sq24);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 歩の不成
        let valid_move = Move::new_move(sq24, sq23, false);

        let result = pos.to_move(valid_move);
        assert!(result.is_some(), "不成の指し手は受け入れられるべき");

        // 返された指し手には駒情報（歩）が付加されている
        let mv = result.unwrap();
        assert_eq!(
            mv.moved_piece_after(),
            Piece::B_PAWN,
            "不成の場合、moved_piece_after は歩であるべき"
        );
    }

    /// 全駒種・全升で、他の升を保ったまま配置と除去ができることを確認。
    #[test]
    fn piece_bitboard_put_remove_preserves_other_squares_for_all_pieces() {
        for color in [Color::Black, Color::White] {
            for id in 1..=PieceType::NUM {
                let pt = PieceType::from_u8(id as u8).unwrap();
                let pc = Piece::new(color, pt);
                let mut pos = Position::new();
                for sq in Square::all() {
                    pos.put_piece(pc, sq);
                }
                for sq in Square::all() {
                    let mut expected = Bitboard::ALL;
                    expected.clear(sq);
                    pos.remove_piece(sq);
                    assert_eq!(pos.pieces_pt(pt), expected);
                    assert_eq!(pos.pieces_c(color), expected);
                    assert_eq!(pos.pieces_c(!color), Bitboard::EMPTY);
                    for (actual, included) in [
                        (
                            pos.golds_bb,
                            matches!(
                                pt,
                                PieceType::Gold
                                    | PieceType::ProPawn
                                    | PieceType::ProLance
                                    | PieceType::ProKnight
                                    | PieceType::ProSilver
                            ),
                        ),
                        (pos.bishop_horse_bb, matches!(pt, PieceType::Bishop | PieceType::Horse)),
                        (pos.rook_dragon_bb, matches!(pt, PieceType::Rook | PieceType::Dragon)),
                        (
                            pos.hdk_bb,
                            matches!(pt, PieceType::Horse | PieceType::Dragon | PieceType::King),
                        ),
                    ] {
                        assert_eq!(actual, if included { expected } else { Bitboard::EMPTY });
                    }
                    pos.put_piece(pc, sq);
                    assert_eq!(pos.pieces_pt(pt), Bitboard::ALL);
                    assert_eq!(pos.pieces_c(color), Bitboard::ALL);
                }
            }
        }
    }

    /// 指し手実行・取り消し後も合成Bitboardの整合性が維持されることを確認
    #[test]
    fn test_composite_bitboard_after_moves() {
        let mut pos = Position::new();
        pos.set_hirate();

        // 何手か指して整合性を確認（角成を含む）
        let moves = ["7g7f", "3c3d", "8h2b+", "3a2b"];
        for mv_str in moves {
            let mv = Move::from_usi(mv_str).unwrap();
            let gives_check = pos.gives_check(mv);
            pos.do_move(mv, gives_check);

            // 毎手後に整合性チェック
            let expected_golds = pos.pieces_pt(PieceType::Gold)
                | pos.pieces_pt(PieceType::ProPawn)
                | pos.pieces_pt(PieceType::ProLance)
                | pos.pieces_pt(PieceType::ProKnight)
                | pos.pieces_pt(PieceType::ProSilver);
            assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after {mv_str}");

            let expected_bh = pos.pieces_pt(PieceType::Bishop) | pos.pieces_pt(PieceType::Horse);
            assert_eq!(pos.bishop_horse(), expected_bh, "bishop_horse_bb mismatch after {mv_str}");

            let expected_rd = pos.pieces_pt(PieceType::Rook) | pos.pieces_pt(PieceType::Dragon);
            assert_eq!(pos.rook_dragon(), expected_rd, "rook_dragon_bb mismatch after {mv_str}");

            let expected_hdk = pos.pieces_pt(PieceType::Horse)
                | pos.pieces_pt(PieceType::Dragon)
                | pos.pieces_pt(PieceType::King);
            assert_eq!(pos.hdk_bb, expected_hdk, "hdk_bb mismatch after {mv_str}");
        }

        // undo_moveでも整合性維持を確認
        for mv_str in moves.iter().rev() {
            let mv = Move::from_usi(mv_str).unwrap();
            pos.undo_move(mv);

            let expected_golds = pos.pieces_pt(PieceType::Gold)
                | pos.pieces_pt(PieceType::ProPawn)
                | pos.pieces_pt(PieceType::ProLance)
                | pos.pieces_pt(PieceType::ProKnight)
                | pos.pieces_pt(PieceType::ProSilver);
            assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after undo {mv_str}");

            let expected_bh = pos.pieces_pt(PieceType::Bishop) | pos.pieces_pt(PieceType::Horse);
            assert_eq!(
                pos.bishop_horse(),
                expected_bh,
                "bishop_horse_bb mismatch after undo {mv_str}"
            );

            let expected_rd = pos.pieces_pt(PieceType::Rook) | pos.pieces_pt(PieceType::Dragon);
            assert_eq!(
                pos.rook_dragon(),
                expected_rd,
                "rook_dragon_bb mismatch after undo {mv_str}"
            );

            let expected_hdk = pos.pieces_pt(PieceType::Horse)
                | pos.pieces_pt(PieceType::Dragon)
                | pos.pieces_pt(PieceType::King);
            assert_eq!(pos.hdk_bb, expected_hdk, "hdk_bb mismatch after undo {mv_str}");
        }
    }

    /// 成り駒が golds_bb に含まれることを確認
    #[test]
    fn test_composite_bitboard_with_promotions() {
        let mut pos = Position::new();
        // 5段目に歩、玉を配置
        pos.set_sfen("4k4/9/9/9/4P4/9/9/9/4K4 b - 1").unwrap();

        let to = Square::from_usi("5d").unwrap();

        // 歩成でと金になる
        let mv = Move::from_usi("5e5d+").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);

        // golds_bbにと金が含まれているはず
        assert!(pos.golds().contains(to), "と金がgolds_bbに含まれていない");

        pos.undo_move(mv);
        assert!(!pos.golds().contains(to), "undo後にと金がgolds_bbに残っている");
    }

    /// 飛車成で rook_dragon_bb の整合性を確認
    #[test]
    fn test_composite_bitboard_rook_promotion() {
        let mut pos = Position::new();
        // 飛車を3段目に配置
        pos.set_sfen("4k4/9/9/9/9/9/4R4/9/4K4 b - 1").unwrap();

        let to = Square::from_usi("5b").unwrap();

        // 飛車成で龍になる
        let mv = Move::from_usi("5g5b+").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);

        // rook_dragon_bbに龍が含まれているはず
        assert!(pos.rook_dragon().contains(to), "龍がrook_dragon_bbに含まれていない");

        // 整合性チェック
        let expected_rd = pos.pieces_pt(PieceType::Rook) | pos.pieces_pt(PieceType::Dragon);
        assert_eq!(pos.rook_dragon(), expected_rd, "rook_dragon_bb mismatch");

        pos.undo_move(mv);
        assert!(!pos.rook_dragon().contains(to), "undo後に龍がrook_dragon_bbに残っている");
    }

    /// 香・桂・銀の成りで golds_bb の整合性を確認
    #[test]
    fn test_composite_bitboard_lance_knight_silver_promotions() {
        // 香成のテスト
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/4L4/9/9/9/9/4K4 b - 1").unwrap();
        let mv = Move::from_usi("5d5c+").unwrap();
        let to = Square::from_usi("5c").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        assert!(pos.golds().contains(to), "成香がgolds_bbに含まれていない");
        let expected_golds = pos.pieces_pt(PieceType::Gold)
            | pos.pieces_pt(PieceType::ProPawn)
            | pos.pieces_pt(PieceType::ProLance)
            | pos.pieces_pt(PieceType::ProKnight)
            | pos.pieces_pt(PieceType::ProSilver);
        assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after 香成");
        pos.undo_move(mv);

        // 桂成のテスト
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/4N4/9/9/9/4K4 b - 1").unwrap();
        let mv = Move::from_usi("5e6c+").unwrap();
        let to = Square::from_usi("6c").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        assert!(pos.golds().contains(to), "成桂がgolds_bbに含まれていない");
        let expected_golds = pos.pieces_pt(PieceType::Gold)
            | pos.pieces_pt(PieceType::ProPawn)
            | pos.pieces_pt(PieceType::ProLance)
            | pos.pieces_pt(PieceType::ProKnight)
            | pos.pieces_pt(PieceType::ProSilver);
        assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after 桂成");
        pos.undo_move(mv);

        // 銀成のテスト
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/4S4/9/9/9/4K4 b - 1").unwrap();
        let mv = Move::from_usi("5e5d+").unwrap();
        let to = Square::from_usi("5d").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);
        assert!(pos.golds().contains(to), "成銀がgolds_bbに含まれていない");
        let expected_golds = pos.pieces_pt(PieceType::Gold)
            | pos.pieces_pt(PieceType::ProPawn)
            | pos.pieces_pt(PieceType::ProLance)
            | pos.pieces_pt(PieceType::ProKnight)
            | pos.pieces_pt(PieceType::ProSilver);
        assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after 銀成");
        pos.undo_move(mv);
    }

    /// 駒を取りながら成る場合の整合性を確認
    #[test]
    fn test_composite_bitboard_capture_and_promote() {
        let mut pos = Position::new();
        // 相手の歩を取りながら成る局面
        pos.set_sfen("4k4/9/9/4p4/4P4/9/9/9/4K4 b - 1").unwrap();

        let mv = Move::from_usi("5e5d+").unwrap();
        let to = Square::from_usi("5d").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);

        // golds_bbにと金が含まれているはず
        assert!(pos.golds().contains(to), "駒を取って成った後、と金がgolds_bbに含まれていない");

        // 整合性チェック
        let expected_golds = pos.pieces_pt(PieceType::Gold)
            | pos.pieces_pt(PieceType::ProPawn)
            | pos.pieces_pt(PieceType::ProLance)
            | pos.pieces_pt(PieceType::ProKnight)
            | pos.pieces_pt(PieceType::ProSilver);
        assert_eq!(pos.golds(), expected_golds, "golds_bb mismatch after capture and promote");

        pos.undo_move(mv);
        assert!(!pos.golds().contains(to), "undo後にと金がgolds_bbに残っている");
    }

    /// 角成で bishop_horse_bb の整合性を確認
    #[test]
    fn test_composite_bitboard_bishop_promotion() {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/4B4/4K4 b - 1").unwrap();

        let to = Square::from_usi("2b").unwrap();

        // 角成で馬になる
        let mv = Move::from_usi("5h2b+").unwrap();
        let gives_check = pos.gives_check(mv);
        pos.do_move(mv, gives_check);

        // bishop_horse_bbに馬が含まれているはず
        assert!(pos.bishop_horse().contains(to), "馬がbishop_horse_bbに含まれていない");

        // 整合性チェック
        let expected_bh = pos.pieces_pt(PieceType::Bishop) | pos.pieces_pt(PieceType::Horse);
        assert_eq!(pos.bishop_horse(), expected_bh, "bishop_horse_bb mismatch");

        pos.undo_move(mv);
        assert!(!pos.bishop_horse().contains(to), "undo後に馬がbishop_horse_bbに残っている");
    }

    // =========================================
    // パス権（Finite Pass Rights）テスト
    // =========================================

    #[test]
    fn test_pass_rights_enabled_default() {
        let mut pos = Position::new();
        pos.set_hirate();
        // デフォルトは無効
        assert!(!pos.is_pass_rights_enabled());
        assert_eq!(pos.pass_rights(Color::Black), 0);
        assert_eq!(pos.pass_rights(Color::White), 0);
    }

    #[test]
    fn test_set_startpos_with_pass_rights() {
        let mut pos = Position::new();
        pos.set_startpos_with_pass_rights(2, 2);

        assert!(pos.is_pass_rights_enabled());
        assert_eq!(pos.pass_rights(Color::Black), 2);
        assert_eq!(pos.pass_rights(Color::White), 2);
        assert!(pos.can_pass()); // 先手番、王手されていない、パス権あり
    }

    #[test]
    fn test_set_sfen_with_pass_rights() {
        let mut pos = Position::new();
        pos.set_sfen_with_pass_rights(
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            3,
            5,
        )
        .unwrap();

        assert!(pos.is_pass_rights_enabled());
        assert_eq!(pos.pass_rights(Color::Black), 3);
        assert_eq!(pos.pass_rights(Color::White), 5);
    }

    #[test]
    fn test_can_pass_requires_enabled() {
        let mut pos = Position::new();
        pos.set_hirate();

        // 無効時は can_pass() = false
        assert!(!pos.is_pass_rights_enabled());
        assert!(!pos.can_pass());

        // 有効化してもパス権0なので can_pass() = false
        pos.set_pass_rights_enabled(true);
        assert!(pos.is_pass_rights_enabled());
        assert!(!pos.can_pass());
    }

    #[test]
    fn test_can_pass_requires_no_check() {
        // 王手状態でパスできないことを確認
        // 5a に後手玉、5b に先手金 → 後手玉に王手
        let sfen = "4k4/4G4/9/9/9/9/9/9/4K4 w - 1";
        let mut pos = Position::new();
        pos.set_sfen_with_pass_rights(sfen, 2, 2).unwrap();

        // 後手番で王手されている
        assert!(pos.in_check(), "White king at 5a should be in check from Gold at 5b");
        assert!(!pos.can_pass()); // 王手中はパス不可
    }

    #[test]
    fn test_pass_rights_hash_consistency() {
        // パス権の有無でハッシュが異なることを確認
        let mut pos_normal = Position::new();
        pos_normal.set_hirate();

        let mut pos_pass = Position::new();
        pos_pass.set_startpos_with_pass_rights(0, 0);

        // パス権(0,0) の場合は通常ルールとキー互換
        // Note: pass_rights_enabled フラグ自体はハッシュに影響しない
        assert_eq!(pos_normal.state().key(), pos_pass.state().key());

        // パス権を設定するとキーが変わる
        pos_pass.set_pass_rights_pair(2, 2);
        assert_ne!(pos_normal.state().key(), pos_pass.state().key());
    }

    #[test]
    fn test_set_pass_rights_enabled_normalizes_on_disable() {
        let mut pos = Position::new();
        pos.set_startpos_with_pass_rights(2, 3);

        assert_eq!(pos.pass_rights(Color::Black), 2);
        assert_eq!(pos.pass_rights(Color::White), 3);

        // 無効化すると (0,0) に正規化される
        pos.set_pass_rights_enabled(false);

        assert!(!pos.is_pass_rights_enabled());
        assert_eq!(pos.pass_rights(Color::Black), 0);
        assert_eq!(pos.pass_rights(Color::White), 0);
    }

    #[test]
    fn test_pass_while_giving_check() {
        // 相手に王手をかけている状態でパス可能
        // 先手が後手玉に王手 → 先手パス → 後手が王手状態になる
        // 5a: 後手玉, 5b: 先手金（後手玉に王手）, 5i: 先手玉
        let sfen = "4k4/4G4/9/9/9/9/9/9/4K4 b - 1";
        let mut pos = Position::new();
        pos.set_sfen_with_pass_rights(sfen, 2, 2).unwrap();

        // 先手番で、後手玉に王手をかけている状態
        assert_eq!(pos.side_to_move(), Color::Black);
        assert!(!pos.in_check()); // 先手は王手されていない
        assert!(pos.can_pass()); // 王手をかけていてもパス可能

        // 先手がパス
        pos.do_pass_move();

        // 後手番になり、後手は王手状態
        assert_eq!(pos.side_to_move(), Color::White);
        assert!(pos.in_check(), "White should be in check after Black's pass");

        // 後手はパスできない（王手中）
        assert!(!pos.can_pass());
    }

    #[test]
    fn test_set_pass_rights_idempotent() {
        // 同じ値で2回呼んでもkeyが変わらない（冪等性）
        let mut pos = Position::new();
        pos.set_startpos_with_pass_rights(2, 3);

        let key1 = pos.state().key();

        // 同じ値で再度設定
        pos.set_pass_rights_pair(2, 3);
        let key2 = pos.state().key();

        assert_eq!(key1, key2, "Setting same pass rights should not change key");

        // 異なる値に変更してから元に戻す
        pos.set_pass_rights_pair(5, 5);
        let key3 = pos.state().key();
        assert_ne!(key1, key3, "Different pass rights should change key");

        pos.set_pass_rights_pair(2, 3);
        let key4 = pos.state().key();
        assert_eq!(key1, key4, "Restoring original pass rights should restore key");
    }

    // =========================================
    // 入玉宣言勝ちのテスト
    // =========================================

    fn make_pos(sfen: &str) -> Position {
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        pos
    }

    #[test]
    fn test_to_move_special_values_do_not_read_board_coordinates() {
        for rank1 in ["4k4", "4k3p", "4k3P"] {
            for turn in ["b", "w"] {
                let mut pos = make_pos(&format!("{rank1}/9/9/9/9/9/9/9/4K4 {turn} - 1"));
                for rights in [None, Some((0, 0)), Some((1, 1))] {
                    if let Some((black, white)) = rights {
                        pos.enable_pass_rights(black, white);
                    }
                    assert_eq!(pos.to_move(Move::PASS), Some(Move::PASS));
                    // 上位の駒情報も、16bit特殊値の正規化時に取り除く。
                    assert_eq!(pos.to_move(Move::PASS.with_piece(Piece::B_PAWN)), Some(Move::PASS));
                    assert_eq!(pos.to_move(Move::WIN), None);
                    assert_eq!(pos.to_move(Move::WIN.with_piece(Piece::B_PAWN)), None);
                    assert_eq!(pos.to_move(Move::NONE), Some(Move::NONE));
                    let can_pass = rights == Some((1, 1));
                    assert_eq!(pos.can_pass(), can_pass);
                    assert_eq!(pos.pseudo_legal(Move::PASS), can_pass);
                    assert_eq!(pos.is_legal(Move::PASS), can_pass);
                }
            }
        }
        let mut checked = make_pos("4k4/9/9/9/9/9/9/4r4/4K4 b - 1");
        checked.enable_pass_rights(1, 1);
        assert!(checked.in_check());
        assert_eq!(checked.to_move(Move::PASS), Some(Move::PASS));
        assert!(!checked.pseudo_legal(Move::PASS));
        assert!(!checked.is_legal(Move::PASS));
    }
    #[test]
    fn test_declaration_win_none_rule() {
        let pos = make_pos("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1");
        assert_eq!(pos.declaration_win(EnteringKingRule::None), Move::NONE);
    }

    #[test]
    fn test_declaration_win_27point_success() {
        // 先手玉1一 + 敵陣に金2銀2歩6=10枚、王手なし
        // 盤上小駒10点 + 持駒 飛2(10点) + 角2(10点) = 30点 >= 28
        // 後手: 玉9九、敵陣外に香2桂2金2銀2歩3+手駒なし
        let sfen = "KGG6/SS7/PPPPPP3/9/9/9/2pppppp1/1ss1gg1nl/4k2nl b 2R2B3p 1";
        let pos = make_pos(sfen);
        let result = pos.declaration_win(EnteringKingRule::Point27);
        assert_eq!(result, Move::WIN, "先手28点以上で宣言勝ち");
    }

    #[test]
    fn test_declaration_win_king_not_in_enemy() {
        // 先手玉が自陣(9九)にいる → 宣言勝ち不可
        let pos = make_pos("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1");
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::NONE);
    }

    #[test]
    fn test_declaration_win_in_check() {
        // 先手玉1一が敵陣だが、後手の飛車9一で王手されている
        let sfen = "K7r/GG7/SSPPPPPP1/9/9/9/2pppppp1/1ss1gg1nl/4k2nl b 2B3p 1";
        let pos = make_pos(sfen);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::NONE);
    }

    #[test]
    fn test_declaration_win_insufficient_pieces() {
        // 先手玉が敵陣だが、敵陣の自駒が10枚未満(6枚のみ: K+GG+SS+P)
        let sfen = "KGGSS1rnl/P8/9/9/9/pp1pppppp/1ss1gg2l/1r5b1/4k2n1 b BNP 1";
        let pos = make_pos(sfen);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::NONE);
    }

    #[test]
    fn test_declaration_win_insufficient_points() {
        // 敵陣に10枚あるが、点数が足りない（小駒10枚=10点+持駒0点=10点 < 28）
        let sfen = "KGGSS4/PPPPPP3/PPPP5/9/9/pp1pppppp/1ss1gg1nl/1r5b1/4k2nl b - 1";
        let pos = make_pos(sfen);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::NONE);
    }

    // 24点法(31点)と27点法(先手28/後手27点)の判定が分かれる境界局面。
    // 実対局由来: 27点法設定のエンジンが宣言し、24点法のサーバーに拒否され得る帯
    // (27〜30点) の局面で、ルールごとの結果が食い違うことを固定する。

    #[test]
    fn test_declaration_win_point24_rejects_29_points_black() {
        // 先手29点(敵陣: 馬・角・飛5点×3 + 小駒7枚、持駒: 金1銀2歩4)、玉2段目、敵陣10枚
        let sfen = "+B+N4R+Pl/KBG2g2l/P+P2P+N3/6p2/2p3s2/4S2L1/G8/7p+l/7+pk b G2S4Pr2n6p 1";
        let pos = make_pos(sfen);
        let info = pos.entering_king_point_info(Color::Black);
        assert_eq!(info.points, 29);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point24), Move::NONE);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::WIN);
    }

    #[test]
    fn declaration_points_required_follow_the_rule_and_handicap() {
        use EnteringKingRule::*;
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .unwrap();
        for (rule, black, white) in [
            (Point27, Some(28), Some(27)),
            (Point27H, Some(28), Some(27)),
            (Point24, Some(31), Some(31)),
            (None, Option::None, Option::None),
            (TryRule, Option::None, Option::None),
        ] {
            assert_eq!(pos.declaration_points_required(rule, Color::Black), black);
            assert_eq!(pos.declaration_points_required(rule, Color::White), white);
        }
        // 後手の飛車が無い 5 点の駒落ちでは、上手 (後手) の必要点だけ下がる。
        pos.set_sfen("lnsgkgsnl/7b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL w - 1")
            .unwrap();
        assert_eq!(pos.declaration_points_required(Point27H, Color::White), Some(22));
        assert_eq!(pos.declaration_points_required(Point24H, Color::Black), Some(31));
        assert_eq!(pos.declaration_points_required(Point27, Color::White), Some(27));
    }

    #[test]
    fn test_declaration_win_point24_rejects_27_points_white() {
        // 後手27点(敵陣: 龍・飛・馬5点×3 + 小駒7枚、持駒: 銀1香1歩3)、玉9段目、敵陣10枚
        let sfen = "K+P7/L+N+P3P2/8+P/B8/9/4s1g2/p+ns3g1+n/2l5+p/1+r2r1+b1k w 2GSNL9Psl3p 1";
        let pos = make_pos(sfen);
        let info = pos.entering_king_point_info(Color::White);
        assert_eq!(info.points, 27);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point24), Move::NONE);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::WIN);
    }

    #[test]
    fn test_declaration_win_point24_rejects_27_points_white_dense_zone() {
        // 後手27点だが敵陣15枚(小駒中心)の別パターン。持駒: 桂1歩3
        let sfen =
            "K+P7/+SP1+b1+B3/9/9/P+L2p4/5g+p2/1pg+lsn2+l/1+rp3+pPk/1+p1rgg1+l+s w S2N5Pn3p 1";
        let pos = make_pos(sfen);
        let info = pos.entering_king_point_info(Color::White);
        assert_eq!(info.points, 27);
        assert_eq!(info.enemy_zone_pieces, 15);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point24), Move::NONE);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::WIN);
    }

    #[test]
    fn test_declaration_win_point24_accepts_31_points_white() {
        // 後手31点(敵陣: 馬・龍5点×2 + 小駒8枚、持駒: 桂2香1歩10)ちょうどで宣言成立
        let sfen = "1+R4+L1K/7PP/6g2/5P1sp/4b2g1/2P4n1/1g1P2Psg/1+bl2+r2l/3sP+n1sk w 2nl10p 1";
        let pos = make_pos(sfen);
        let info = pos.entering_king_point_info(Color::White);
        assert_eq!(info.points, 31);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point24), Move::WIN);
        assert_eq!(pos.declaration_win(EnteringKingRule::Point27), Move::WIN);
    }

    #[test]
    fn test_count_total_piece_points_startpos() {
        let pos = make_pos("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1");
        assert_eq!(pos.count_total_piece_points(), 56);
    }

    #[test]
    fn test_enemy_field() {
        let ef_black = Position::enemy_field(Color::Black);
        assert!(ef_black.contains(Square::new(File::File5, Rank::Rank1)));
        assert!(ef_black.contains(Square::new(File::File5, Rank::Rank3)));
        assert!(!ef_black.contains(Square::new(File::File5, Rank::Rank4)));

        let ef_white = Position::enemy_field(Color::White);
        assert!(ef_white.contains(Square::new(File::File5, Rank::Rank7)));
        assert!(ef_white.contains(Square::new(File::File5, Rank::Rank9)));
        assert!(!ef_white.contains(Square::new(File::File5, Rank::Rank6)));
    }

    // =========================================
    // トライルールのテスト
    // =========================================

    #[test]
    fn test_try_rule_success() {
        // 先手玉6一(File6,Rank1)がトライ升5一に隣接、5一が空で敵の利きもない
        let pos = make_pos("3K5/9/9/9/9/9/9/9/4k4 b 2r2b4g4s4n4l18p 1");
        let result = pos.declaration_win(EnteringKingRule::TryRule);
        assert!(result.is_normal(), "トライ成功時は玉の移動手を返す");
        assert_eq!(result.to(), Square::new(File::File5, Rank::Rank1));
    }

    #[test]
    fn test_try_rule_not_adjacent() {
        // 先手玉3一がトライ升5一に隣接していない（2マス離れている）
        let pos = make_pos("2K6/9/9/9/9/9/9/9/4k4 b 2r2b4g4s4n4l18p 1");
        assert_eq!(
            pos.declaration_win(EnteringKingRule::TryRule),
            Move::NONE,
            "トライ升に隣接していなければ NONE"
        );
    }

    #[test]
    fn test_try_rule_own_piece_on_target() {
        // 先手玉4一がトライ升5一に隣接しているが、5一に自駒（金）がある
        let pos = make_pos("3GK4/9/9/9/9/9/9/9/4k4 b 2r2b3g4s4n4l18p 1");
        assert_eq!(
            pos.declaration_win(EnteringKingRule::TryRule),
            Move::NONE,
            "トライ升に自駒があれば NONE"
        );
    }

    #[test]
    fn test_try_rule_enemy_attacks_target() {
        // 先手玉4一がトライ升5一に隣接、5一は空だが後手の飛車5九が利いている
        let pos = make_pos("4K4/9/9/9/9/9/9/9/4kr3 b 2b4g4s4n4l18p 1");
        assert_eq!(
            pos.declaration_win(EnteringKingRule::TryRule),
            Move::NONE,
            "トライ升に敵の利きがあれば NONE"
        );
    }

    #[test]
    fn quiet_ply_tracks_moves_and_is_restored_on_undo() {
        let mut pos = make_pos("4k4/9/9/4p4/4R4/9/4P4/9/4K4 b G 1");
        for text in ["5i4i", "5a4a"] {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv));
        }
        assert_eq!(pos.state().quiet_ply, 2);
        pos.do_null_move();
        assert_eq!(pos.state().quiet_ply, 2);
        pos.undo_null_move();
        for text in ["5g5f", "5e5d", "G*7g"] {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv));
            assert_eq!(pos.state().quiet_ply, 0, "{text}");
            pos.undo_move(mv);
            assert_eq!(pos.state().quiet_ply, 2, "{text}");
        }
    }

    #[test]
    fn pass_moves_restore_position_state() {
        let mut pos = Position::new();
        pos.set_startpos_with_pass_rights(3, 2);
        let key = pos.state().key();
        let ply = pos.game_ply();
        for (i, (side, black, white)) in [
            (Color::White, 2, 2),
            (Color::Black, 2, 1),
            (Color::White, 1, 1),
        ]
        .into_iter()
        .enumerate()
        {
            pos.do_move(Move::PASS, false);
            assert_eq!(pos.side_to_move(), side);
            assert_eq!(pos.pass_rights(Color::Black), black);
            assert_eq!(pos.pass_rights(Color::White), white);
            assert_eq!(pos.game_ply(), ply + i as i32 + 1);
            assert_eq!(usize::from(pos.state().quiet_ply), i + 1);
            assert_ne!(pos.state().key(), key);
            assert!(!pos.in_check());
        }
        for _ in 0..3 {
            pos.undo_move(Move::PASS);
        }
        assert_eq!(pos.side_to_move(), Color::Black);
        assert_eq!(pos.pass_rights(Color::Black), 3);
        assert_eq!(pos.pass_rights(Color::White), 2);
        assert_eq!(pos.game_ply(), ply);
        assert_eq!(pos.state().key(), key);
    }

    /// 盤面・手駒・手番・手数（= SFEN に載る情報）だけから決まる状態。
    ///
    /// do_move の差分更新結果と、SFEN から組み立て直した局面とで一致しなければならない。
    /// 千日手情報・連続王手カウンタ・plies_from_null・直前の指し手・取った駒は
    /// 手順に依存して SFEN に載らないので、ここには含めない。
    /// パス権はキーに混ざるが、このテストでは無効（両者 0）なので差は出ない。
    #[derive(Debug, PartialEq)]
    struct DerivedState {
        hand_snapshot: Hand,
        sfen: String,
        key: u64,
        board_key: u64,
        hand_key: u64,
        pawn_key: u64,
        minor_piece_key: u64,
        non_pawn_key: [u64; Color::NUM],
        by_type: [Bitboard; PieceType::NUM + 1],
        by_color: [Bitboard; Color::NUM],
        golds: Bitboard,
        bishop_horse: Bitboard,
        rook_dragon: Bitboard,
        hdk: Bitboard,
        king_square: [Square; Color::NUM],
        checkers: Bitboard,
        blockers_for_king: [Bitboard; Color::NUM],
        pinners: [Bitboard; Color::NUM],
        check_squares: [Bitboard; CHECK_SQUARES_SIZE],
        material_value: Value,
    }

    #[test]
    fn hand_snapshot_tracks_side_to_move_across_all_move_paths() {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/4p4/4P4/9/9/9/9/4K4 b S2s 1").unwrap();
        pos.set_pass_rights_enabled(true);
        pos.set_pass_rights_pair(2, 2);
        let initial = RestoredState::of(&pos);
        for text in ["5d5c+", "S*4d", "P*4e", "5a6a"] {
            assert_eq!(pos.state().hand_snapshot, pos.hand(pos.side_to_move()));
            let before = RestoredState::of(&pos);
            pos.do_null_move();
            assert_eq!(pos.state().hand_snapshot, pos.hand(pos.side_to_move()));
            pos.undo_null_move();
            assert_eq!(RestoredState::of(&pos), before);
            pos.do_pass_move();
            assert_eq!(pos.state().hand_snapshot, pos.hand(pos.side_to_move()));
            pos.undo_pass_move();
            assert_eq!(RestoredState::of(&pos), before);

            let mv = Move::from_usi(text).unwrap();
            assert!(pos.pseudo_legal(mv) && pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv));
            assert_eq!(pos.state().hand_snapshot, pos.hand(pos.side_to_move()));

            let mut fresh = Position::new();
            fresh.set_sfen(&pos.to_sfen()).unwrap();
            assert_eq!(fresh.state().hand_snapshot, pos.state().hand_snapshot);
            let json = Position::from_board_state_json(&pos.to_board_state_json()).unwrap();
            assert_eq!(json.state().hand_snapshot, pos.state().hand_snapshot);
        }
        for text in ["5a6a", "P*4e", "S*4d", "5d5c+"] {
            pos.undo_move(Move::from_usi(text).unwrap());
            assert_eq!(pos.state().hand_snapshot, pos.hand(pos.side_to_move()));
        }
        assert_eq!(RestoredState::of(&pos), initial);
    }

    #[test]
    fn repetition_with_asymmetric_hands_for_both_sides() {
        for (side, cycle) in [
            ("b", ["5i5h", "5a5b", "5h5i", "5b5a"]),
            ("w", ["5a5b", "5i5h", "5b5a", "5h5i"]),
        ] {
            let mut pos = Position::new();
            pos.set_sfen(&format!("4k4/9/9/9/9/9/9/9/4K4 {side} P2p 1")).unwrap();
            for _ in 0..3 {
                for text in cycle {
                    let mv = Move::from_usi(text).unwrap();
                    pos.do_move(mv, pos.gives_check(mv));
                }
                assert_eq!(pos.repetition_state(16), RepetitionState::Draw);
            }
            assert_eq!(pos.repetition_state(0), RepetitionState::Draw);
        }
    }

    impl DerivedState {
        fn of(pos: &Position) -> Self {
            let st = pos.cur_state();
            Self {
                hand_snapshot: st.hand_snapshot,
                sfen: pos.to_sfen(),
                key: pos.key(),
                board_key: st.board_key,
                hand_key: st.hand_key,
                pawn_key: st.pawn_key,
                minor_piece_key: st.minor_piece_key,
                non_pawn_key: st.non_pawn_key,
                by_type: pos.by_type,
                by_color: pos.by_color,
                golds: pos.golds_bb,
                bishop_horse: pos.bishop_horse_bb,
                rook_dragon: pos.rook_dragon_bb,
                hdk: pos.hdk_bb,
                king_square: pos.king_square,
                checkers: st.checkers,
                blockers_for_king: st.blockers_for_king,
                pinners: st.pinners,
                check_squares: st.check_squares,
                material_value: st.material_value,
            }
        }
    }

    /// undo_move で元に戻るべき状態。`DerivedState` に加えて、手順に依存する
    /// StateInfo の項目とスタック位置も含める。
    #[derive(Debug, PartialEq)]
    struct RestoredState {
        derived: DerivedState,
        state_idx: usize,
        plies_from_null: i32,
        quiet_ply: u16,
        continuous_check: [i32; Color::NUM],
        pass_rights: u8,
        repetition: i32,
        repetition_times: i32,
        repetition_type: RepetitionState,
        captured_piece: Piece,
        last_move: Move,
    }

    impl RestoredState {
        fn of(pos: &Position) -> Self {
            let st = pos.cur_state();
            Self {
                derived: DerivedState::of(pos),
                state_idx: pos.state_idx,
                plies_from_null: st.plies_from_null,
                quiet_ply: st.quiet_ply,
                continuous_check: st.continuous_check,
                pass_rights: st.pass_rights,
                repetition: st.repetition,
                repetition_times: st.repetition_times,
                repetition_type: st.repetition_type,
                captured_piece: st.captured_piece,
                last_move: st.last_move,
            }
        }
    }

    /// 1 局面ぶんの不変条件: 差分更新した状態が SFEN からの再計算と一致し、
    /// 生成した合法手が判定関数と矛盾しないこと。
    fn assert_playout_position_invariants(
        playout: &crate::position::playout_test_support::RandomPlayout,
    ) {
        use crate::movegen::{MoveList, generate_legal, generate_legal_all};

        let pos = &playout.pos;
        let us = pos.side_to_move();

        // (i)(ii) 差分更新したキー・bitboard・王手情報が、SFEN からの再計算と一致する。
        // DerivedState は SFEN 文字列も含むので、SFEN の往復が安定していることも同時に確認できる。
        let sfen = pos.to_sfen();
        let mut fresh = Position::new();
        fresh.set_sfen(&sfen).unwrap_or_else(|e| {
            panic!(
                "to_sfen の出力を set_sfen で読めない: {e:?} sfen={sfen}: {}",
                playout.describe()
            )
        });
        assert_eq!(
            DerivedState::of(pos),
            DerivedState::of(&fresh),
            "差分更新と再計算が不一致: {}",
            playout.describe()
        );
        // 利き数は feature 構成によっては差分更新されず dirty のままになるので、
        // 維持されているときだけ再計算と比べる（既定の feature では常に維持される）。
        if !pos.board_effects_dirty {
            assert!(
                pos.board_effects == fresh.board_effects && pos.long_effects == fresh.long_effects,
                "利き数の差分更新と再計算が不一致: {}",
                playout.describe()
            );
        }

        // (iii) 生成した合法手は pseudo_legal / is_legal の両方を満たす
        let mut legal_all = MoveList::new();
        generate_legal_all(pos, &mut legal_all);
        for &mv in legal_all.iter() {
            assert!(
                pos.pseudo_legal(mv) && pos.is_legal(mv),
                "生成手 {} が pseudo_legal={} is_legal={}: {}",
                mv.to_usi(),
                pos.pseudo_legal(mv),
                pos.is_legal(mv),
                playout.describe()
            );
        }
        // 探索用の生成（一部の不成を省く）は全合法手の部分集合
        let mut legal = MoveList::new();
        generate_legal(pos, &mut legal);
        for &mv in legal.iter() {
            assert!(
                legal_all.contains(mv),
                "generate_legal の {} が generate_legal_all に無い: {}",
                mv.to_usi(),
                playout.describe()
            );
        }

        // (iv) 手番でない側の玉に王手がかかったままの局面へは到達しない
        assert!(
            pos.attackers_to_c(pos.king_square(!us), us).is_empty(),
            "手番でない側の玉に王手がかかっている: {}",
            playout.describe()
        );
    }

    #[cfg(debug_assertions)]
    fn assert_reference_check_info(pos: &Position, context: &str) {
        for color in [Color::Black, Color::White] {
            let (blockers, pinners) =
                reference_blockers_and_pinners(pos, color, pos.occupied(), Bitboard::EMPTY);
            debug_assert_eq!(
                pos.cur_state().blockers_for_king[color.index()],
                blockers,
                "blockers が不一致: color={color:?}: {context}"
            );
            debug_assert_eq!(
                pos.cur_state().pinners[color.index()],
                pinners,
                "pinners が不一致: color={color:?}: {context}"
            );
        }
        let them = !pos.side_to_move();
        debug_assert_eq!(
            pos.cur_state().check_squares[CS_IDX_LANCE],
            lance_effect(them, pos.king_square(them), pos.occupied()),
            "香の王手升が不一致: {context}"
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    fn random_playouts_check_info_matches_reference() {
        use crate::position::playout_test_support::RandomPlayout;

        for index in 0..60 {
            let mut playout = RandomPlayout::new(0xC4EC_1F00, index);
            assert_reference_check_info(&playout.pos, &playout.describe());
            for _ in 0..300 {
                if playout.step().is_none() {
                    break;
                }
                let context = playout.describe();
                assert_reference_check_info(&playout.pos, &context);
                let mut fresh = Position::new();
                let sfen = playout.pos.to_sfen();
                fresh.set_sfen(&sfen).unwrap_or_else(|e| {
                    panic!("to_sfen の出力を set_sfen で読めない: {e:?} sfen={sfen}: {context}")
                });
                assert_reference_check_info(&fresh, &format!("SFEN から再計算: {context}"));
                if !playout.pos.in_check() {
                    playout.pos.do_null_move();
                    assert_reference_check_info(&playout.pos, &format!("null move 後: {context}"));
                    playout.pos.undo_null_move();
                    assert_reference_check_info(
                        &playout.pos,
                        &format!("null move undo 後: {context}"),
                    );
                }
            }
            let moves = playout.moves().to_vec();
            for (undone, &mv) in moves.iter().rev().enumerate() {
                playout.pos.undo_move(mv);
                assert_reference_check_info(
                    &playout.pos,
                    &format!("末尾から {} 手 undo 後: {}", undone + 1, playout.describe()),
                );
            }
        }
    }

    #[test]
    fn check_info_handles_collinear_snipers() {
        // 63bit境界の両側で、複数sniper・両色blocker・両手番を必ず通す。
        for file in ["1", "8"] {
            for blocker in ["P", "p"] {
                for side in ["b", "w"] {
                    let rank = |piece: &str| {
                        if file == "1" {
                            format!("8{piece}")
                        } else {
                            format!("1{piece}7")
                        }
                    };
                    let sfen = format!(
                        "{}/9/{}/9/{}/9/{}/9/{} {side} - 1",
                        rank("k"),
                        rank("r"),
                        rank("r"),
                        rank(blocker),
                        rank("K")
                    );
                    let mut reference = Position::new();
                    reference.set_sfen(&sfen).unwrap();
                    let actual = reference.clone();
                    recompute_reference_check_info(&mut reference);
                    assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual), "{sfen}");
                    assert_eq!(actual.state().blockers_for_king[Color::Black.index()].count(), 1);
                    assert_eq!(
                        actual.state().pinners[Color::Black.index()].count(),
                        if blocker == "P" { 2 } else { 0 }
                    );
                }
            }
        }
    }

    #[test]
    fn check_info_matches_reference_playouts() {
        use crate::movegen::{MoveList, generate_legal_all};
        use crate::position::playout_test_support::{PERFT_MATSURI, PERFT_MIDGAME};
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        const SEED: u64 = 0x00C1_1C12;
        let mut counts = [0usize; 5]; // 通常手・駒打ち・成り・王手・null move
        for game in 0..120 {
            let mut rng = Xoshiro256PlusPlus::seed_from_u64(SEED + game);
            let mut reference = Position::new();
            match game % 3 {
                0 => reference.set_hirate(),
                1 => reference.set_sfen(PERFT_MATSURI).unwrap(),
                _ => reference.set_sfen(PERFT_MIDGAME).unwrap(),
            }
            let mut actual = reference.clone();
            recompute_reference_check_info(&mut reference);
            assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual));
            let mut moves = Vec::new();
            for ply in 0..400 {
                let mut legal = MoveList::new();
                generate_legal_all(&reference, &mut legal);
                if legal.is_empty() {
                    break;
                }
                let mv = legal.at(rng.random_range(0..legal.len()));
                let gives_check = reference.gives_check(mv);
                assert_eq!(gives_check, actual.gives_check(mv));
                counts[0] += 1;
                counts[1] += usize::from(mv.is_drop());
                counts[2] += usize::from(mv.is_promote());
                counts[3] += usize::from(gives_check);
                reference.do_move(mv, gives_check);
                recompute_reference_check_info(&mut reference);
                actual.do_move(mv, gives_check);
                moves.push(mv);
                assert_eq!(
                    RestoredState::of(&reference),
                    RestoredState::of(&actual),
                    "seed={SEED:#x} game={game} ply={ply} mv={mv:?}"
                );

                if !reference.in_check() && ply % 7 == 0 {
                    counts[4] += 1;
                    reference.do_null_move();
                    recompute_reference_check_info(&mut reference);
                    actual.do_null_move();
                    assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual));
                    // null move後の実手とslot再利用も比較する。
                    let mut replies = MoveList::new();
                    generate_legal_all(&reference, &mut replies);
                    if !replies.is_empty() {
                        let reply = replies.at(rng.random_range(0..replies.len()));
                        let check = reference.gives_check(reply);
                        reference.do_move(reply, check);
                        recompute_reference_check_info(&mut reference);
                        actual.do_move(reply, check);
                        assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual));
                        reference.undo_move(reply);
                        actual.undo_move(reply);
                    }
                    reference.undo_null_move();
                    actual.undo_null_move();
                    assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual));
                }
            }
            for mv in moves.into_iter().rev() {
                reference.undo_move(mv);
                actual.undo_move(mv);
                assert_eq!(RestoredState::of(&reference), RestoredState::of(&actual));
            }
        }
        assert!(counts[0] >= 30_000, "比較した通常手が不足: {counts:?}");
        assert!(counts[1..].iter().all(|&count| count > 100), "網羅不足: {counts:?}");
        eprintln!("check info比較 [通常手, 駒打ち, 成り, 王手, null]: {counts:?}");
    }

    /// ランダムプレイアウトで到達した全局面（最終手の後も含む）で不変条件を確認し、
    /// 最後に全手を undo すると初期局面へ戻ることを確認する。
    ///
    /// 失敗時のメッセージにある `position startpos moves ...` で手順を再現できる。
    #[test]
    fn random_playouts_preserve_state_and_keys() {
        use crate::position::playout_test_support::RandomPlayout;

        const SEED: u64 = 0x5EED_2026_0922;
        const PLAYOUTS: u64 = 60;
        const MAX_PLIES: usize = 300;

        for index in 0..PLAYOUTS {
            let mut playout = RandomPlayout::new(SEED, index);
            let initial_pos = playout.pos.clone();
            let initial = RestoredState::of(&initial_pos);

            assert_playout_position_invariants(&playout);
            for _ in 0..MAX_PLIES {
                if playout.step().is_none() {
                    break;
                }
                assert_playout_position_invariants(&playout);
            }

            let moves = playout.moves().to_vec();
            for &mv in moves.iter().rev() {
                playout.pos.undo_move(mv);
            }
            assert_eq!(
                RestoredState::of(&playout.pos),
                initial,
                "全手 undo 後に初期局面へ戻らない: {}",
                playout.describe()
            );
            if !playout.pos.board_effects_dirty {
                assert!(
                    playout.pos.board_effects == initial_pos.board_effects
                        && playout.pos.long_effects == initial_pos.long_effects,
                    "全手 undo 後に利き数が初期局面へ戻らない: {}",
                    playout.describe()
                );
            }
        }
    }
}
