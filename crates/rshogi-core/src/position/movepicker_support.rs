//! MovePicker サポートメソッド
//!
//! MovePicker が必要とする Position のメソッドを実装する。

use super::Position;
use super::pos::STEP_ATTACKS;
use crate::bitboard::{
    BISHOP_STEP, Bitboard, Direct, ROOK_STEP, RookBishopEffects, between_bb, bishop_effect,
    direct_of, gold_effect, king_effect, knight_effect, lance_effect, lance_step_effect,
    pawn_effect, ray_effect, rook_effect, silver_effect,
};
use crate::movegen::{ExtMoveBuffer, GenType, generate_evasions, generate_with_type};
use crate::types::{Color, Move, Piece, PieceType, Rank, Square, Value};

// 未成の歩・香・桂が、その段で行き所のない駒になるか。
#[inline]
fn is_dead_piece(pt: PieceType, color: Color, to: Square) -> bool {
    match pt {
        PieceType::Pawn | PieceType::Lance => to.rank().relative(color) == Rank::Rank1,
        PieceType::Knight => to.rank().relative(color) <= Rank::Rank2,
        _ => false,
    }
}
impl Position {
    // =========================================================================
    // 指し手の妥当性チェック
    // =========================================================================

    /// pseudo-legal チェック（TT手の妥当性確認用）
    ///
    /// 指し手が現在の局面で pseudo-legal かどうかを確認する。
    /// 完全な合法性（自玉への王手回避など）はチェックしない。
    ///
    /// 王手中の不正な手を早期リジェクトする。
    /// 行き所のない駒の打ち・不成は拒否する。合法な不成は探索用の省略をせず残す。
    ///
    /// ## パフォーマンスについて
    ///
    /// この最適化によるNPS改善は誤差範囲内（+0.3%）だった。
    /// これはTT手検証で王手中の不正な手が出現する頻度が低いため。
    /// パフォーマンスよりもコードの正確性向上が主な目的。
    pub fn pseudo_legal(&self, m: Move) -> bool {
        if m.is_none() {
            return false;
        }

        // PASS の場合は can_pass() で判定
        if m.is_pass() {
            return self.can_pass();
        }

        let us = self.side_to_move();
        let to = m.to();

        if m.is_drop() {
            // 駒打ち
            let pt = m.drop_piece_type();

            if is_dead_piece(pt, us, to) {
                return false;
            }

            // 手駒にあるか
            if !self.hand(us).has(pt) {
                return false;
            }

            // 移動先が空きか
            if self.piece_on(to).is_some() {
                return false;
            }

            // 王手中の合駒チェック
            if self.in_check() {
                let checkers = self.checkers();
                debug_assert!(
                    !checkers.is_empty(),
                    "checkers should not be empty when in_check() is true"
                );
                let checker_sq = checkers.lsb().unwrap();

                // 両王手なら合駒不可
                if checkers.count() > 1 {
                    return false;
                }

                // 王と王手駒の間に打つ手でなければ不可
                let king_sq = self.king_square(us);
                if !between_bb(checker_sq, king_sq).contains(to) {
                    return false;
                }
            }

            // 二歩チェック（歩の場合）
            if pt == PieceType::Pawn {
                let file_mask = crate::bitboard::FILE_BB[to.file().index()];
                if !(self.pieces(us, PieceType::Pawn) & file_mask).is_empty() {
                    return false;
                }
            }

            true
        } else {
            // 駒移動
            let from = m.from();
            let pc = self.piece_on(from);

            // 移動元に自分の駒があるか
            if pc.is_none() || pc.color() != us {
                return false;
            }

            // 駒の動きとして正しいか
            let pt = pc.piece_type();
            if !m.is_promote() && is_dead_piece(pt, us, to) {
                return false;
            }
            let occupied = self.occupied();

            // 成りフラグの検証
            // TTからの手が現在の局面の駒種と一致しない場合のパニックを防ぐ
            if m.is_promote() {
                // 成りフラグが立っている場合、駒種が成れるかチェック
                if !pt.can_promote() {
                    return false;
                }
                // 成れる段（敵陣 = from or to が敵陣）かどうかチェック
                let in_enemy_zone = if us == Color::Black {
                    from.rank().index() <= 2 || to.rank().index() <= 2
                } else {
                    from.rank().index() >= 6 || to.rank().index() >= 6
                };
                if !in_enemy_zone {
                    return false;
                }
            }

            let attacks = match pt {
                PieceType::Pawn => pawn_effect(us, from),
                PieceType::Lance => lance_effect(us, from, occupied),
                PieceType::Knight => knight_effect(us, from),
                PieceType::Silver => silver_effect(us, from),
                PieceType::Gold
                | PieceType::ProPawn
                | PieceType::ProLance
                | PieceType::ProKnight
                | PieceType::ProSilver => gold_effect(us, from),
                PieceType::Bishop => bishop_effect(from, occupied),
                PieceType::Rook => rook_effect(from, occupied),
                PieceType::Horse => bishop_effect(from, occupied) | king_effect(from),
                PieceType::Dragon => rook_effect(from, occupied) | king_effect(from),
                PieceType::King => king_effect(from),
            };

            if !attacks.contains(to) {
                return false;
            }

            // 移動先に自分の駒がないか
            let to_pc = self.piece_on(to);
            if to_pc.is_some() && to_pc.color() == us {
                return false;
            }

            // 成りの場合、成れない駒は成れない
            if m.is_promotion() && !pt.can_promote() {
                return false;
            }

            // 全合法手生成モードでない場合の不成の制限
            // 特殊な詰み手順（歩不成での打ち歩詰め回避、角不成での利き調整など）の
            // 発見を可能にするため、本実装では有効化しない。
            // NPS改善も誤差範囲内だったため、制限しないことによるデメリットはない。
            //
            // if !m.is_promotion() {
            //     match pt {
            //         PieceType::Pawn => {
            //             // 歩の不成: 敵陣での不成を禁止
            //             if is_enemy_field(us, to) {
            //                 return false;
            //             }
            //         }
            //         PieceType::Lance => {
            //             // 香の不成: 1-2段目（先手）/ 8-9段目（後手）への不成を禁止
            //             if is_deep_enemy_field(us, to) {
            //                 return false;
            //             }
            //         }
            //         PieceType::Bishop | PieceType::Rook => {
            //             // 大駒の不成: 敵陣に関わる移動での不成を禁止
            //             if is_enemy_field(us, from) || is_enemy_field(us, to) {
            //                 return false;
            //             }
            //         }
            //         _ => {}
            //     }
            // }

            // 王手中の駒移動チェック
            let checkers = self.checkers();
            if !checkers.is_empty() {
                // 玉以外を動かす場合
                if pt != PieceType::King {
                    // 両王手なら玉を動かす以外は不可
                    if checkers.count() > 1 {
                        return false;
                    }

                    // 王手を遮断しているか、王手駒を取る手でなければ不可
                    debug_assert!(
                        !checkers.is_empty(),
                        "checkers should not be empty in this branch"
                    );
                    let checker_sq = checkers.lsb().unwrap();
                    let king_sq = self.king_square(us);
                    let valid_targets = between_bb(checker_sq, king_sq) | checkers;
                    if !valid_targets.contains(to) {
                        return false;
                    }
                }
            }

            true
        }
    }

    // =========================================================================
    // 指し手に関する情報取得
    // =========================================================================

    /// 指し手で動く駒を取得
    ///
    /// PASSの場合は Piece::NONE を返す
    #[inline]
    pub fn moved_piece(&self, m: Move) -> Piece {
        if m.is_pass() {
            Piece::NONE
        } else if m.is_drop() {
            // 駒打ちの場合は、手番と駒種から駒を構築
            Piece::make(self.side_to_move(), m.drop_piece_type())
        } else {
            self.piece_on(m.from())
        }
    }

    /// capture_stage: 捕獲手かどうか（ProbCut等の判定用）
    ///
    /// PASSは捕獲手ではない
    #[inline]
    pub fn capture_stage(&self, m: Move) -> bool {
        !m.is_pass() && !m.is_drop() && self.piece_on(m.to()).is_some()
    }

    /// pseudo-legal判定（生成モード指定版）
    ///
    /// 互換性のため `generate_all_legal_moves` パラメータを受け取るが、
    /// 合法な不成の省略は行わないため、常に `pseudo_legal()` と同じ動作をする。
    #[inline]
    pub fn pseudo_legal_with_all(&self, m: Move, _generate_all_legal_moves: bool) -> bool {
        self.pseudo_legal(m)
    }

    /// 取る手かどうか
    #[inline]
    pub fn is_capture(&self, m: Move) -> bool {
        // PASS は駒を取らない
        if m.is_pass() || m.is_drop() {
            false
        } else {
            self.piece_on(m.to()).is_some()
        }
    }

    /// 指し手で動いた後の駒（成り後・打ち駒を含む）を取得
    #[inline]
    pub fn moved_piece_after_move(&self, m: Move) -> Piece {
        debug_assert!(m.has_piece_info(), "Move must carry piece info");
        m.moved_piece_after()
    }

    /// 取る手または成る手かどうか
    #[inline]
    pub fn is_capture_or_promotion(&self, m: Move) -> bool {
        self.is_capture(m) || m.is_promotion()
    }

    /// 取る手または歩成りの手かどうか（ProbCut用）
    /// capture_or_pawn_promotion
    #[inline]
    pub fn capture_or_pawn_promotion(&self, m: Move) -> bool {
        self.is_capture(m)
            || (m.is_promotion() && self.moved_piece(m).piece_type() == PieceType::Pawn)
    }

    // =========================================================================
    // 指し手生成（MovePicker用）
    // =========================================================================

    /// 捕獲手を生成（ExtMoveBufferに直接書き込み）
    ///
    /// generate関数がExtMoveBufferに直接書き込むため、中間バッファ不要。
    pub fn generate_captures(&self, moves: &mut ExtMoveBuffer) -> usize {
        if self.in_check() {
            // 王手回避手を生成してから捕獲手のみフィルタ
            generate_evasions(self, moves);
            moves.retain(|m| self.is_capture(m));
        } else {
            generate_with_type(self, GenType::CapturesProPlus, moves, None);
        }
        moves.len()
    }

    // =========================================================================
    // SEE (Static Exchange Evaluation)
    // =========================================================================

    /// SEE >= threshold かどうかを判定（swap/resアルゴリズム）
    ///
    /// 静的駒交換評価を判定する。
    /// 成りボーナスは考慮しない。
    pub fn see_ge(&self, m: Move, threshold: Value) -> bool {
        // PASSは駒交換が発生しないので >= 0
        if m.is_pass() {
            return threshold.raw() <= 0;
        }

        let is_drop = m.is_drop();
        let to = m.to();

        // swap = PieceValue[piece_on(to)] - threshold
        // 取られる駒の価値（駒打ちは空きマスに打つので 0）
        let captured_value = if is_drop {
            0
        } else {
            let captured = self.piece_on(to);
            if captured.is_some() {
                see_piece_value(captured.piece_type())
            } else {
                0
            }
        };
        let mut swap = captured_value - threshold.raw();

        // toの駒価値がthreshold未満 → 取り返されなくてもfalse
        if swap < 0 {
            return false;
        }

        // swap = PieceValue[from_pt] - swap
        // 動かす駒の価値（駒打ちは打つ駒種）
        let from_value = if is_drop {
            see_piece_value(m.drop_piece_type())
        } else {
            see_piece_value(self.piece_on(m.from()).piece_type())
        };
        swap = from_value - swap;

        // 動かす駒を取り返されても閾値以上 → true
        if swap <= 0 {
            return true;
        }

        // occupied = pieces() ^ from ^ to
        // 駒打ちの場合は from を無効化（XORしない）
        let mut occupied = if is_drop {
            self.occupied() ^ Bitboard::from_square(to)
        } else {
            self.occupied() ^ Bitboard::from_square(m.from()) ^ Bitboard::from_square(to)
        };
        let mut stm = self.side_to_move();
        let mut attackers = match self.first_recapture(to, stm, swap, occupied) {
            FirstRecapture::None => return true,
            FirstRecapture::Winning => return false,
            FirstRecapture::Unknown { attackers } => attackers,
        };
        let mut res = 1i32;

        loop {
            stm = !stm;
            attackers &= occupied;

            let mut stm_attackers = attackers & self.pieces_c(stm);
            if stm_attackers.is_empty() {
                break;
            }

            // ピン処理 — ピンされた駒は攻撃に参加できない
            // pinners(~stm): stmの玉をピンしている(!stm側の)駒
            // rshogi の pinners[c] は「!c側の駒がc側の王をピンしている」という意味なので、
            // stm の王をピンしている駒を取得するには pinners[stm] を使う
            if !(self.state().pinners[stm.index()] & occupied).is_empty() {
                stm_attackers &= !self.blockers_for_king(stm);
                if stm_attackers.is_empty() {
                    break;
                }
            }

            res ^= 1;

            // 最も価値の低い攻撃駒を選択
            let (attacker_sq, attacker_value) = self.least_valuable_attacker(stm_attackers);

            // swap = PieceValue[pt] - swap; if (swap < res) break;
            swap = attacker_value - swap;
            if swap < res {
                break;
            }

            // 玉で取る場合の特別処理
            if attacker_value == see_piece_value(PieceType::King) {
                return if !(attackers & self.pieces_c(!stm)).is_empty() {
                    res ^ 1 != 0
                } else {
                    res != 0
                };
            }

            // 駒をoccupiedから取り除く
            occupied ^= Bitboard::from_square(attacker_sq);

            // X-ray攻撃の追加: attacker_sqが遮っていた背後の駒を追加
            if let Some(dir) = direct_of(to, attacker_sq) {
                let ray = ray_effect(dir, to, occupied);
                let extras = match dir {
                    Direct::RU | Direct::RD | Direct::LU | Direct::LD => ray & self.bishop_horse(),
                    Direct::U => {
                        ray & (self.rook_dragon() | self.pieces(Color::White, PieceType::Lance))
                    }
                    Direct::D => {
                        ray & (self.rook_dragon() | self.pieces(Color::Black, PieceType::Lance))
                    }
                    Direct::L | Direct::R => ray & self.rook_dragon(),
                };
                attackers |= extras;
            }
        }

        res != 0
    }

    /// `to` への最初の取り返しの結果を、遠方駒の利きを求めずに分かる範囲で先に調べる。
    /// 分からなければ、両者の攻め駒を全部求めて返す。
    ///
    /// 相手は最も安い駒で取り返すので、`swap` より安い近接駒が 1 枚でもあれば、
    /// 残りの攻め駒によらず相手の得で終わる。
    #[inline(always)]
    fn first_recapture(
        &self,
        to: Square,
        us: Color,
        swap: i32,
        occupied: Bitboard,
    ) -> FirstRecapture {
        let them = !us;
        let state = self.state();
        let mut recapturers = self.pieces_c(them);
        if (state.pinners[them.index()] & occupied).is_not_empty() {
            recapturers &= !self.blockers_for_king(them);
        }
        let steps = &STEP_ATTACKS[us.index()][to.index()];
        let pawns = steps.pawn & self.pieces_pt(PieceType::Pawn);
        let knights = steps.knight & self.pieces_pt(PieceType::Knight);
        let silvers = steps.silver & self.pieces_pt(PieceType::Silver);
        let golds = steps.gold & self.golds();

        // 駒種の値が swap より小さいときだけ全ビットを残す。
        let cheaper = |bb: Bitboard, pt: PieceType| {
            let mask = ((see_piece_value(pt) < swap) as u64).wrapping_neg();
            Bitboard::new(bb.p0() & mask, bb.p1() & mask)
        };
        let cheap = cheaper(pawns, PieceType::Pawn)
            | cheaper(knights, PieceType::Knight)
            | cheaper(silvers, PieceType::Silver)
            | cheaper(golds, PieceType::Gold);
        if (cheap & recapturers).is_not_empty() {
            return FirstRecapture::Winning;
        }

        let hdk = self.horse_dragon_king();
        let near = pawns | knights | silvers | golds | ((steps.silver | steps.gold) & hdk);
        let lances = self.pieces_pt(PieceType::Lance);
        let their_lances = lance_step_effect(us, to) & lances;
        let far = (BISHOP_STEP[to.index()] & self.bishop_horse())
            | (ROOK_STEP[to.index()] & self.rook_dragon())
            | their_lances;
        if ((near | far) & recapturers).is_empty() {
            return FirstRecapture::None;
        }

        // 近接駒の利きは求めた分を使い、自分の側と遠方駒だけを足して全部の攻め駒にする。
        let our_steps = &STEP_ATTACKS[them.index()][to.index()];
        let ours = self.pieces_c(us);
        let our_near = (our_steps.pawn & self.pieces_pt(PieceType::Pawn))
            | (our_steps.knight & self.pieces_pt(PieceType::Knight))
            | (our_steps.silver & (self.pieces_pt(PieceType::Silver) | hdk))
            | (our_steps.gold & (self.golds() | hdk));
        let sliders = RookBishopEffects::new(to, occupied);
        let straights = self.rook_dragon()
            | (their_lances & self.pieces_c(them))
            | (lance_step_effect(them, to) & lances & ours);
        let attackers = (near & self.pieces_c(them))
            | (our_near & ours)
            | (sliders.bishop() & self.bishop_horse())
            | (sliders.rook() & straights);
        FirstRecapture::Unknown { attackers }
    }

    /// 最も価値の低い攻撃駒を探す（成りは考慮しない）。`attackers` は片方の手番の駒だけで、空でないこと。
    fn least_valuable_attacker(&self, attackers: Bitboard) -> (Square, i32) {
        // 価値の低い順にチェック（成り考慮なし）
        // Pawn(90) → Lance(315) → Knight(405) → Silver(495)
        // → GOLDS(540): Gold,ProPawn,ProLance,ProKnight,ProSilver
        // → Bishop(855) → Rook(990) → Horse(945) → Dragon(1395) → King
        // 注: Rook(990)がHorse(945)より先は（価値昇順ではない）

        // Pawn
        let bb = attackers & self.pieces_pt(PieceType::Pawn);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Pawn));
        }
        // Lance
        let bb = attackers & self.pieces_pt(PieceType::Lance);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Lance));
        }
        // Knight
        let bb = attackers & self.pieces_pt(PieceType::Knight);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Knight));
        }
        // Silver (495 < Gold 540)
        let bb = attackers & self.pieces_pt(PieceType::Silver);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Silver));
        }
        // GOLDS (Gold, ProPawn, ProLance, ProKnight, ProSilver) — すべて540
        // 結合bitboardのLSBを選択する（個別駒種ごとにチェックすると
        // 異なるマスが選ばれ、x-ray discoveryが変わる）
        let bb = attackers & self.golds();
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Gold));
        }
        // Bishop (855)
        let bb = attackers & self.pieces_pt(PieceType::Bishop);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Bishop));
        }
        // Rook(990) を Horse(945) より先に選択
        // この順序は SEE の取り返し駒の選択に影響するため、固定した bench のノード数を保つよう変えない
        // Rook (990)
        let bb = attackers & self.pieces_pt(PieceType::Rook);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Rook));
        }
        // Horse (945)
        let bb = attackers & self.pieces_pt(PieceType::Horse);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Horse));
        }
        // Dragon
        let bb = attackers & self.pieces_pt(PieceType::Dragon);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::Dragon));
        }
        // King
        let bb = attackers & self.pieces_pt(PieceType::King);
        if !bb.is_empty() {
            return (bb.lsb_unchecked(), see_piece_value(PieceType::King));
        }

        unreachable!(
            "least_valuable_attacker should always find an attacker when attackers is non-empty"
        );
    }
}

/// 静的駒交換で、相手が最初に取り返したときの結果
enum FirstRecapture {
    /// 取り返せる駒が無い
    None,
    /// 相手の得で終わる
    Winning,
    /// その先の取り合いまで調べる必要がある。`attackers` は両者の攻め駒の全部
    Unknown { attackers: Bitboard },
}

// =============================================================================
// ヘルパー関数
// =============================================================================

/// SEE用の駒価値
fn see_piece_value(pt: PieceType) -> i32 {
    // 表は 16 要素なので、& 15 で添字が必ず範囲内に収まる (境界検査を残さない)。
    SEE_PIECE_VALUES[pt as usize & 15]
}

const SEE_PIECE_VALUES: [i32; 16] = {
    use PieceType::*;
    let mut table = [0; 16];
    table[Pawn as usize] = 90;
    table[Lance as usize] = 315;
    table[Knight as usize] = 405;
    table[Silver as usize] = 495;
    table[Gold as usize] = 540;
    table[ProPawn as usize] = 540;
    table[ProLance as usize] = 540;
    table[ProKnight as usize] = 540;
    table[ProSilver as usize] = 540;
    table[Bishop as usize] = 855;
    table[Horse as usize] = 945;
    table[Rook as usize] = 990;
    table[Dragon as usize] = 1395;
    table[King as usize] = 15000;
    table
};

// 【参考実装】成らない手の制限用ヘルパー関数
// pseudo_legal 内のコメントアウトされた実装で使用する。
//
// /// 敵陣かどうか（1-3段目/7-9段目）
// #[inline]
// fn is_enemy_field(us: Color, sq: Square) -> bool {
//     match us {
//         Color::Black => sq.rank().index() < 3,
//         Color::White => sq.rank().index() > 5,
//     }
// }
//
// /// 深い敵陣かどうか（1-2段目/8-9段目）- 香の不成禁止用
// #[inline]
// fn is_deep_enemy_field(us: Color, sq: Square) -> bool {
//     match us {
//         Color::Black => sq.rank().index() < 2,
//         Color::White => sq.rank().index() > 6,
//     }
// }

// =============================================================================
// テスト
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    use crate::types::{File, Rank};

    #[test]
    fn test_input_drop_rank_constraints_match_all_legal_generation() {
        use crate::movegen::{MoveList, generate_legal_all};
        for (color, turn, hand) in [(Color::Black, "b", "NLP"), (Color::White, "w", "nlp")] {
            let mut pos = Position::new();
            pos.set_sfen(&format!("k8/9/9/9/9/9/9/9/8K {turn} {hand} 1")).unwrap();
            let mut generated = MoveList::new();
            generate_legal_all(&pos, &mut generated);
            for (pt, first_legal_rank) in [
                (PieceType::Pawn, 1),
                (PieceType::Lance, 1),
                (PieceType::Knight, 2),
            ] {
                for relative_rank in Rank::ALL {
                    let to = Square::new(File::File5, relative_rank.relative(color));
                    let mv = pos.to_move(Move::new_drop(pt, to)).unwrap();
                    let expected = relative_rank.index() >= first_legal_rank;
                    assert_eq!(pos.pseudo_legal(mv), expected, "{turn}: {mv:?}");
                    for all in [false, true] {
                        assert_eq!(pos.pseudo_legal_with_all(mv, all), expected);
                    }
                    assert_eq!(
                        generated.iter().any(|candidate| candidate.raw() == mv.raw()),
                        expected
                    );
                    if expected {
                        assert!(pos.is_legal(mv));
                    }
                }
            }
        }
    }

    #[test]
    fn test_input_non_promotion_rank_constraints_match_all_legal_generation() {
        use crate::movegen::{MoveList, generate_legal_all};
        // 座標は先手視点。後手は段を反転する。
        for (piece, from, to, expected) in [
            ('P', "5b", "5a", false),
            ('L', "5b", "5a", false),
            ('N', "5c", "4a", false),
            ('N', "5d", "4b", false),
            ('P', "5c", "5b", true),
            ('L', "5d", "5b", true),
            ('N', "5e", "4c", true),
            ('B', "5d", "4c", true),
            ('R', "5d", "5c", true),
        ] {
            for (color, turn) in [(Color::Black, "b"), (Color::White, "w")] {
                let mirror = |usi: &str| {
                    let sq = Square::from_usi(usi).unwrap();
                    Square::new(sq.file(), sq.rank().relative(color))
                };
                let from = mirror(from);
                let to = mirror(to);
                let piece = if color == Color::Black {
                    piece
                } else {
                    piece.to_ascii_lowercase()
                };
                let mut rows = vec!["9".to_string(); 9];
                rows[0] = "k8".into();
                rows[8] = "8K".into();
                rows[from.rank().index()] = format!("4{piece}4");
                let mut pos = Position::new();
                pos.set_sfen(&format!("{} {turn} - 1", rows.join("/"))).unwrap();
                let mut generated = MoveList::new();
                generate_legal_all(&pos, &mut generated);
                for promote in [false, true] {
                    let mv = pos.to_move(Move::new_move(from, to, promote)).unwrap();
                    let accepted = promote || expected;
                    assert_eq!(pos.pseudo_legal(mv), accepted, "{turn}: {mv:?}");
                    for all in [false, true] {
                        assert_eq!(pos.pseudo_legal_with_all(mv, all), accepted);
                    }
                    assert_eq!(
                        generated.iter().any(|candidate| candidate.raw() == mv.raw()),
                        accepted
                    );
                    if accepted {
                        assert!(pos.is_legal(mv));
                    }
                }
            }
        }
    }

    /// 1 枚取るごとに利きを全部求め直す、近道の無い静的駒交換
    fn see_ge_reference(pos: &Position, m: Move, threshold: i32) -> bool {
        let to = m.to();
        let (mut occupied, moved) = if m.is_drop() {
            (pos.occupied(), m.drop_piece_type())
        } else {
            let from = Bitboard::from_square(m.from());
            (pos.occupied() & !from, pos.piece_on(m.from()).piece_type())
        };
        let captured = pos.piece_on(to);
        let gain = if captured.is_some() {
            see_piece_value(captured.piece_type())
        } else {
            0
        };
        let mut swap = gain - threshold;
        if swap < 0 {
            return false;
        }
        swap = see_piece_value(moved) - swap;
        if swap <= 0 {
            return true;
        }
        occupied ^= Bitboard::from_square(to);
        let mut stm = pos.side_to_move();
        let mut res = 1;
        loop {
            stm = !stm;
            let attackers = pos.attackers_to_occ(to, occupied) & occupied;
            let mut mine = attackers & pos.pieces_c(stm);
            if (pos.state().pinners[stm.index()] & occupied).is_not_empty() {
                mine &= !pos.blockers_for_king(stm);
            }
            if mine.is_empty() {
                return res != 0;
            }
            res ^= 1;
            let (sq, value) = pos.least_valuable_attacker(mine);
            swap = value - swap;
            if swap < res {
                return res != 0;
            }
            if value == see_piece_value(PieceType::King) {
                let answered = (attackers & pos.pieces_c(!stm)).is_not_empty();
                return (res != 0) != answered;
            }
            occupied ^= Bitboard::from_square(sq);
        }
    }

    #[test]
    fn see_ge_matches_reference_on_random_playouts() {
        use crate::movegen::{MoveList, generate_legal_all};
        use crate::position::playout_test_support::RandomPlayout;

        let mut results = [0u32; 2];
        for index in 0..40 {
            let mut playout = RandomPlayout::new(0x5345_4521, index);
            for _ in 0..200 {
                let mut list = MoveList::new();
                generate_legal_all(&playout.pos, &mut list);
                for &mv in list.iter() {
                    for threshold in [-1100, -541, -496, -406, -316, -75, 0, 1, 90, 450, 900] {
                        let actual = playout.pos.see_ge(mv, Value::new(threshold));
                        assert_eq!(
                            actual,
                            see_ge_reference(&playout.pos, mv, threshold),
                            "{} {} {threshold}",
                            playout.pos.to_sfen(),
                            mv.to_usi()
                        );
                        results[usize::from(actual)] += 1;
                    }
                }
                if playout.step().is_none() {
                    break;
                }
            }
        }
        assert!(results.iter().all(|&count| count > 10_000), "{results:?}");
    }

    #[test]
    fn test_see_ge_simple_capture() {
        let mut pos = Position::new();
        let sq55 = Square::new(File::File5, Rank::Rank5);
        let sq54 = Square::new(File::File5, Rank::Rank4);
        let sq59 = Square::new(File::File5, Rank::Rank9);
        let sq51 = Square::new(File::File5, Rank::Rank1);

        // 5五に先手歩、5四に後手金
        pos.put_piece(Piece::B_PAWN, sq55);
        pos.put_piece(Piece::W_GOLD, sq54);
        pos.put_piece(Piece::B_KING, sq59);
        pos.put_piece(Piece::W_KING, sq51);
        pos.king_square[Color::Black.index()] = sq59;
        pos.king_square[Color::White.index()] = sq51;

        // 5四歩（金を取る）→ 金の価値を得る
        let m = Move::new_move(sq55, sq54, false);
        assert!(pos.see_ge(m, Value::new(0)));
        assert!(pos.see_ge(m, Value::new(400))); // 金(540) - 歩(90) = 450 > 400
    }

    /// X-ray攻撃のテスト: to を占有から外さないと誤って得と判定されるケース
    ///
    /// 配置（先手番）:
    /// - 5四: 先手歩（from）
    /// - 5五: 後手歩（to）
    /// - 5八: 後手飛
    ///
    /// 5四歩で5五の歩を取ると、後手飛のX-rayが通り交換は損。
    /// to を占有から外さない旧実装では飛車の利きが見えず、SEE が誤って true になる。
    #[test]
    fn test_see_xray_attack() {
        let mut pos = Position::new();
        let from = Square::new(File::File5, Rank::Rank4);
        let to = Square::new(File::File5, Rank::Rank5);
        let rook_sq = Square::new(File::File5, Rank::Rank8);
        let b_king = Square::new(File::File1, Rank::Rank9);
        let w_king = Square::new(File::File9, Rank::Rank1);

        pos.put_piece(Piece::B_PAWN, from);
        pos.put_piece(Piece::W_PAWN, to);
        pos.put_piece(Piece::W_ROOK, rook_sq);
        pos.put_piece(Piece::B_KING, b_king);
        pos.put_piece(Piece::W_KING, w_king);
        pos.king_square[Color::Black.index()] = b_king;
        pos.king_square[Color::White.index()] = w_king;
        pos.side_to_move = Color::Black;

        let m = Move::new_move(from, to, false);

        assert!(!pos.see_ge(m, Value::new(80)), "X-ray rook should make the capture unfavorable");
    }

    /// 成りフラグ検証テスト: 成れない駒（金）に成りフラグが立っている手は pseudo_legal で弾く
    #[test]
    fn test_pseudo_legal_rejects_invalid_promote_on_gold() {
        let mut pos = Position::new();
        let from = Square::new(File::File5, Rank::Rank9);
        let to = Square::new(File::File5, Rank::Rank8);
        let king_sq = Square::new(File::File1, Rank::Rank9);
        let enemy_king = Square::new(File::File1, Rank::Rank1);

        pos.put_piece(Piece::B_GOLD, from);
        pos.put_piece(Piece::B_KING, king_sq);
        pos.put_piece(Piece::W_KING, enemy_king);
        pos.king_square[Color::Black.index()] = king_sq;
        pos.king_square[Color::White.index()] = enemy_king;

        // 金に成りフラグを付けた不正な手
        let invalid_promote = Move::new_move(from, to, true);
        assert!(!pos.pseudo_legal(invalid_promote), "Gold with promote flag should be rejected");

        // 金の通常移動は許可
        let valid_move = Move::new_move(from, to, false);
        assert!(pos.pseudo_legal(valid_move), "Gold normal move should be allowed");
    }

    // =========================================================================
    // 王手中の pseudo_legal テスト
    // =========================================================================

    /// 両王手時は駒打ち不可
    #[test]
    fn test_pseudo_legal_drop_double_check() {
        let mut pos = Position::new();

        // 配置: 先手玉59、後手玉51、後手飛55（縦の王手）、後手角77（斜めの王手）
        // → 両王手なので合駒不可
        let b_king = Square::new(File::File5, Rank::Rank9);
        let w_king = Square::new(File::File5, Rank::Rank1);
        let w_rook = Square::new(File::File5, Rank::Rank5);
        let w_bishop = Square::new(File::File7, Rank::Rank7);

        pos.put_piece(Piece::B_KING, b_king);
        pos.put_piece(Piece::W_KING, w_king);
        pos.put_piece(Piece::W_ROOK, w_rook);
        pos.put_piece(Piece::W_BISHOP, w_bishop);
        pos.king_square[Color::Black.index()] = b_king;
        pos.king_square[Color::White.index()] = w_king;
        pos.side_to_move = Color::Black;
        // checkers を手動で設定（テスト用）
        let king_sq = pos.king_square(Color::Black);
        let checkers = pos.attackers_to(king_sq) & pos.pieces_c(Color::White);
        pos.state_stack.last_mut().unwrap().checkers = checkers;

        // 手駒に金を追加
        pos.hand[Color::Black.index()] = pos.hand[Color::Black.index()].add(PieceType::Gold);

        // 両王手なので、どこに打っても不可
        let drop_56 = Move::new_drop(PieceType::Gold, Square::new(File::File5, Rank::Rank6));
        let drop_68 = Move::new_drop(PieceType::Gold, Square::new(File::File6, Rank::Rank8));
        assert!(!pos.pseudo_legal(drop_56), "Drop should be illegal during double check");
        assert!(!pos.pseudo_legal(drop_68), "Drop should be illegal during double check");
    }

    /// 飛車による王手で合駒可能（王と王手駒の間に打つ）
    #[test]
    fn test_pseudo_legal_drop_interpose_rook() {
        let mut pos = Position::new();

        // 配置: 先手玉59、後手玉51、後手飛55（縦の王手）
        let b_king = Square::new(File::File5, Rank::Rank9);
        let w_king = Square::new(File::File5, Rank::Rank1);
        let w_rook = Square::new(File::File5, Rank::Rank5);

        pos.put_piece(Piece::B_KING, b_king);
        pos.put_piece(Piece::W_KING, w_king);
        pos.put_piece(Piece::W_ROOK, w_rook);
        pos.king_square[Color::Black.index()] = b_king;
        pos.king_square[Color::White.index()] = w_king;
        pos.side_to_move = Color::Black;
        // checkers を手動で設定（テスト用）
        let king_sq = pos.king_square(Color::Black);
        let checkers = pos.attackers_to(king_sq) & pos.pieces_c(Color::White);
        pos.state_stack.last_mut().unwrap().checkers = checkers;

        // 手駒に金を追加
        pos.hand[Color::Black.index()] = pos.hand[Color::Black.index()].add(PieceType::Gold);

        // 王と飛車の間（56, 57, 58）に打つのは合法
        let drop_56 = Move::new_drop(PieceType::Gold, Square::new(File::File5, Rank::Rank6));
        let drop_57 = Move::new_drop(PieceType::Gold, Square::new(File::File5, Rank::Rank7));
        let drop_58 = Move::new_drop(PieceType::Gold, Square::new(File::File5, Rank::Rank8));
        assert!(pos.pseudo_legal(drop_56), "Drop at 56 should be legal (interpose)");
        assert!(pos.pseudo_legal(drop_57), "Drop at 57 should be legal (interpose)");
        assert!(pos.pseudo_legal(drop_58), "Drop at 58 should be legal (interpose)");

        // 王と飛車の間以外（例: 45）に打つのは不可
        let drop_45 = Move::new_drop(PieceType::Gold, Square::new(File::File4, Rank::Rank5));
        assert!(!pos.pseudo_legal(drop_45), "Drop at 45 should be illegal (not interposing)");
    }

    /// 王手中の駒移動（遮断）
    #[test]
    fn test_pseudo_legal_move_interpose() {
        let mut pos = Position::new();

        // 配置: 先手玉59、後手玉51、後手飛55、先手金68
        let b_king = Square::new(File::File5, Rank::Rank9);
        let w_king = Square::new(File::File5, Rank::Rank1);
        let w_rook = Square::new(File::File5, Rank::Rank5);
        let b_gold = Square::new(File::File6, Rank::Rank8);

        pos.put_piece(Piece::B_KING, b_king);
        pos.put_piece(Piece::W_KING, w_king);
        pos.put_piece(Piece::W_ROOK, w_rook);
        pos.put_piece(Piece::B_GOLD, b_gold);
        pos.king_square[Color::Black.index()] = b_king;
        pos.king_square[Color::White.index()] = w_king;
        pos.side_to_move = Color::Black;
        // checkers を手動で設定（テスト用）
        let king_sq = pos.king_square(Color::Black);
        let checkers = pos.attackers_to(king_sq) & pos.pieces_c(Color::White);
        pos.state_stack.last_mut().unwrap().checkers = checkers;

        // 金を58に動かして遮断（合法）
        let gold_interpose = Move::new_move(b_gold, Square::new(File::File5, Rank::Rank8), false);
        assert!(pos.pseudo_legal(gold_interpose), "Gold move to interpose should be legal");

        // 金を67に動かす（遮断にならない、不合法）
        let gold_not_interpose =
            Move::new_move(b_gold, Square::new(File::File6, Rank::Rank7), false);
        assert!(
            !pos.pseudo_legal(gold_not_interpose),
            "Gold move not interposing should be illegal"
        );
    }
}
