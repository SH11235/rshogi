//! stm-tokens-v2 の追加特徴。stm-tokens-v1 の 96 token の後に、局面全体の特徴と
//! マスごとの利き・当たりの特徴を u8 で並べる。
//!
//! 行の並び: `[token 96][局面全体 6 (有効時)][マス 81 × 33 (有効時)]`。
//! マスの並びと自分・相手は token と同じく手番側から見た向きにそろえる。

use anyhow::{Result, ensure};
use rshogi_core::bitboard::{
    Bitboard, bishop_effect, dragon_effect, gold_effect, horse_effect, king_effect, knight_effect,
    lance_effect, pawn_effect, rook_effect, silver_effect,
};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, EnteringKingRule, Piece, PieceType, Square};

use crate::tokens::{self, TOKEN_COUNT};

/// 局面全体の特徴の数。
pub const POSITION_FEATURES: usize = 6;
/// マスごとの特徴の数。
pub const SQUARE_FEATURES: usize = 33;
const SQUARES: usize = 81;
/// マスの特徴の合計。
pub const SQUARE_BLOCK: usize = SQUARES * SQUARE_FEATURES;

/// 局面全体の特徴の位置。
pub const POSITION_CHECK: usize = 0;
pub const POSITION_OWN_DECLARATION: usize = 1;
pub const POSITION_OPPONENT_DECLARATION: usize = 2;
pub const POSITION_OWN_POINTS: usize = 3;
pub const POSITION_OPPONENT_POINTS: usize = 4;
pub const POSITION_PLIES_TO_DRAW: usize = 5;
/// 引き分けまでの手数はこの値で頭打ちにする。
pub const PLIES_TO_DRAW_MAX: u8 = 50;

/// マスごとの特徴の位置。駒の種類は token の駒 ID - 1 の順。
pub const SQUARE_OWN_ATTACKER_TYPES: usize = 0;
pub const SQUARE_OPPONENT_ATTACKER_TYPES: usize = 14;
pub const SQUARE_OWN_ATTACKS: usize = 28;
pub const SQUARE_OPPONENT_ATTACKS: usize = 29;
pub const SQUARE_ATTACKED: usize = 30;
pub const SQUARE_UNDEFENDED: usize = 31;
pub const SQUARE_FORK: usize = 32;
/// 利きの数はこの値で頭打ちにする。
pub const ATTACKS_MAX: u8 = 5;

/// 局面全体の特徴が依存する対局規則。推論のキャッシュの照合にも含める。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PositionRules {
    /// この手数を超えた局面を引き分けとする。
    pub max_game_ply: i32,
    pub entering_king_rule: EnteringKingRule,
}

impl Default for PositionRules {
    fn default() -> Self {
        Self {
            max_game_ply: 512,
            entering_king_rule: EnteringKingRule::Point27,
        }
    }
}

impl PositionRules {
    /// `color` が入玉宣言に要る点数。宣言の判定と同じ規則で求め、点数法でない規則では 0。
    pub fn declaration_points(self, position: &Position, color: Color) -> u8 {
        position
            .declaration_points_required(self.entering_king_rule, color)
            .map_or(0, |points| points.min(u32::from(u8::MAX)) as u8)
    }

    /// 引き分けまでに指せる残りの手数。0 は今の手番の着手で手数の上限に届くことを表す。
    pub fn plies_to_draw(self, game_ply: i32) -> u8 {
        (i64::from(self.max_game_ply) - i64::from(game_ply)).clamp(0, PLIES_TO_DRAW_MAX.into())
            as u8
    }
}

/// stm-tokens-v2 で足す特徴の組。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TokenFeatures {
    /// マスごとの利いている駒の種類・利きの数・当たり・両取り。
    pub attacks: bool,
    /// 王手・入玉宣言に要る点数・駒の点数・引き分けまでの手数。値は規則に依存する。
    pub position: Option<PositionRules>,
}

const NAME_ATTACKS: &str = "stm-tokens-v2-attacks";
const NAME_POSITION: &str = "stm-tokens-v2-position";
const NAME_BOTH: &str = "stm-tokens-v2-attacks-position";

impl TokenFeatures {
    /// モデルの入力形式名から特徴の組を読む。局面全体の特徴の規則は `rules` を使う。
    pub fn from_name(name: &str, rules: PositionRules) -> Option<Self> {
        let (attacks, position) = match name {
            NAME_ATTACKS => (true, false),
            NAME_POSITION => (false, true),
            NAME_BOTH => (true, true),
            _ => return None,
        };
        Some(Self {
            attacks,
            position: position.then_some(rules),
        })
    }

    /// モデルの metadata に書く入力形式名。
    pub fn name(self) -> &'static str {
        match (self.attacks, self.position.is_some()) {
            (true, false) => NAME_ATTACKS,
            (false, true) => NAME_POSITION,
            (true, true) => NAME_BOTH,
            (false, false) => "stm-tokens-v2",
        }
    }

    /// token と追加特徴を合わせた 1 局面の byte 数。
    pub fn row_len(self) -> usize {
        TOKEN_COUNT
            + if self.position.is_some() {
                POSITION_FEATURES
            } else {
                0
            }
            + if self.attacks { SQUARE_BLOCK } else { 0 }
    }

    /// 特徴を 1 つ以上含むか。
    pub fn is_valid(self) -> bool {
        self.attacks || self.position.is_some()
    }
}

/// キャッシュの照合に使う長さ。token と局面全体の特徴だけで局面の入力が決まる。
pub const KEY_LEN: usize = TOKEN_COUNT + 8;

/// 行からキャッシュの照合に使う key を作る。マスの特徴は token から決まるので含めない。
pub fn row_key(row: &[u8], features: TokenFeatures) -> [u8; KEY_LEN] {
    let mut key = [0; KEY_LEN];
    let len = if features.position.is_some() {
        TOKEN_COUNT + POSITION_FEATURES
    } else {
        TOKEN_COUNT
    };
    key[..len].copy_from_slice(&row[..len]);
    key
}

/// 1 局面の token と追加特徴を `row` に書く。`row` の長さは [`TokenFeatures::row_len`]。
pub fn encode_row(position: &Position, features: TokenFeatures, row: &mut [u8]) -> Result<()> {
    encode_row_with_ply(position, position.game_ply(), features, row)
}

/// 局面の手数の代わりに `game_ply` で引き分けまでの手数を求める。手数を持たない局面の変換に使う。
pub fn encode_row_with_ply(
    position: &Position,
    game_ply: i32,
    features: TokenFeatures,
    row: &mut [u8],
) -> Result<()> {
    encode_key_with_ply(position, game_ply, features, row)?;
    encode_square_block(position, features, row);
    Ok(())
}

/// 照合キーに要る token と局面全体の特徴だけを書く。マスの特徴は [`encode_square_block`] で書く。
pub fn encode_key_with_ply(
    position: &Position,
    game_ply: i32,
    features: TokenFeatures,
    row: &mut [u8],
) -> Result<()> {
    ensure!(features.is_valid(), "stm-tokens-v2 requires at least one feature group");
    ensure!(row.len() == features.row_len(), "incorrect stm-tokens-v2 row length");
    let (tokens, rest) = row.split_at_mut(TOKEN_COUNT);
    tokens.copy_from_slice(&tokens::encode(position)?);
    if let Some(rules) = features.position {
        let block = &mut rest[..POSITION_FEATURES];
        encode_position(position, game_ply, rules, block.try_into().expect("position block"));
    }
    Ok(())
}

/// 行のマスの特徴を書く。利きを持たない組では何もしない。
pub fn encode_square_block(position: &Position, features: TokenFeatures, row: &mut [u8]) {
    if features.attacks {
        let start = row.len() - SQUARE_BLOCK;
        encode_squares(position, &mut row[start..]);
    }
}

fn piece_points(piece: PieceType) -> u8 {
    match piece {
        PieceType::Bishop | PieceType::Rook | PieceType::Horse | PieceType::Dragon => 5,
        PieceType::King => 0,
        _ => 1,
    }
}

fn points(position: &Position, color: Color) -> u8 {
    let board: u8 = position
        .pieces_c(color)
        .iter()
        .map(|square| piece_points(position.piece_on(square).piece_type()))
        .sum();
    let hand = position.hand(color);
    let hand: u32 = [
        PieceType::Pawn,
        PieceType::Lance,
        PieceType::Knight,
        PieceType::Silver,
        PieceType::Gold,
        PieceType::Bishop,
        PieceType::Rook,
    ]
    .into_iter()
    .map(|piece| hand.count(piece) * u32::from(piece_points(piece)))
    .sum();
    board + hand as u8
}

fn encode_position(
    position: &Position,
    game_ply: i32,
    rules: PositionRules,
    block: &mut [u8; POSITION_FEATURES],
) {
    let turn = position.side_to_move();
    block[POSITION_CHECK] = u8::from(position.in_check());
    block[POSITION_OWN_DECLARATION] = rules.declaration_points(position, turn);
    block[POSITION_OPPONENT_DECLARATION] = rules.declaration_points(position, turn.opponent());
    block[POSITION_OWN_POINTS] = points(position, turn);
    block[POSITION_OPPONENT_POINTS] = points(position, turn.opponent());
    block[POSITION_PLIES_TO_DRAW] = rules.plies_to_draw(game_ply);
}

fn attacks_from(piece: Piece, square: Square, occupied: Bitboard) -> Bitboard {
    let color = piece.color();
    match piece.piece_type() {
        PieceType::Pawn => pawn_effect(color, square),
        PieceType::Lance => lance_effect(color, square, occupied),
        PieceType::Knight => knight_effect(color, square),
        PieceType::Silver => silver_effect(color, square),
        PieceType::Gold
        | PieceType::ProPawn
        | PieceType::ProLance
        | PieceType::ProKnight
        | PieceType::ProSilver => gold_effect(color, square),
        PieceType::Bishop => bishop_effect(square, occupied),
        PieceType::Rook => rook_effect(square, occupied),
        PieceType::King => king_effect(square),
        PieceType::Horse => horse_effect(square, occupied),
        PieceType::Dragon => dragon_effect(square, occupied),
    }
}

fn encode_squares(position: &Position, block: &mut [u8]) {
    debug_assert_eq!(block.len(), SQUARE_BLOCK);
    let turn = position.side_to_move();
    let occupied = position.occupied();
    let pawns = position.pieces_pt(PieceType::Pawn);
    let targets = [
        position.pieces_c(Color::Black) & !pawns,
        position.pieces_c(Color::White) & !pawns,
    ];
    // 実際の向きのマスごとに、手番側 (0) と相手側 (1) の利き。
    let mut types = [[0u16; 2]; SQUARES];
    let mut counts = [[0u8; 2]; SQUARES];
    block.fill(0);
    for square in occupied.iter() {
        let piece = position.piece_on(square);
        let side = usize::from(piece.color() != turn);
        let attacks = attacks_from(piece, square, occupied);
        let bit = 1 << (tokens::piece_id(piece.piece_type()) - 1);
        for target in attacks.iter() {
            types[target.index()][side] |= bit;
            counts[target.index()][side] += 1;
        }
        if (attacks & targets[piece.color().opponent().index()]).count() >= 2 {
            block[normalized(square, turn) * SQUARE_FEATURES + SQUARE_FORK] = 1;
        }
    }
    for index in 0..SQUARES {
        let square = Square::from_u8(index as u8).expect("board square");
        let row = &mut block[normalized(square, turn) * SQUARE_FEATURES..][..SQUARE_FEATURES];
        for side in 0..2 {
            let start = [SQUARE_OWN_ATTACKER_TYPES, SQUARE_OPPONENT_ATTACKER_TYPES][side];
            for kind in 0..14 {
                row[start + kind] = u8::from(types[index][side] & (1 << kind) != 0);
            }
            row[SQUARE_OWN_ATTACKS + side] = counts[index][side].min(ATTACKS_MAX);
        }
        let piece = position.piece_on(square);
        if piece != Piece::NONE {
            let side = usize::from(piece.color() != turn);
            let attackers = counts[index][1 - side];
            row[SQUARE_ATTACKED] = u8::from(attackers > 0);
            row[SQUARE_UNDEFENDED] = u8::from(attackers > 0 && counts[index][side] == 0);
        }
    }
}

fn normalized(square: Square, turn: Color) -> usize {
    if turn == Color::Black {
        square.index()
    } else {
        square.inverse().index()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: TokenFeatures = TokenFeatures {
        attacks: true,
        position: Some(PositionRules {
            max_game_ply: 512,
            entering_king_rule: EnteringKingRule::Point27,
        }),
    };
    const FIXTURE: &str = "tests/fixtures/stm-tokens-v2.json";

    fn row(sfen: &str, features: TokenFeatures) -> Result<Vec<u8>> {
        let mut position = Position::new();
        position.set_sfen(sfen)?;
        let mut row = vec![0; features.row_len()];
        encode_row(&position, features, &mut row)?;
        Ok(row)
    }

    fn square(row: &[u8], index: usize) -> &[u8] {
        &row[TOKEN_COUNT + POSITION_FEATURES + index * SQUARE_FEATURES..][..SQUARE_FEATURES]
    }

    // 5e (index 40) に先手の 8 枚が利き、5a の飛車が後手玉と 5e の銀を両取りする。
    const CROWDED: &str = "k3R4/9/6B2/9/4sG3/3SGS3/3N1N3/9/4K4 w - 1";

    #[test]
    fn counts_clamp_and_threats_follow_the_side_to_move() -> Result<()> {
        let row = row(CROWDED, ALL)?;
        // 後手番なので 5e は 180 度回して 40 のまま、先手の駒は相手の駒。
        let target = square(&row, 40);
        assert_eq!(target[SQUARE_OPPONENT_ATTACKS], ATTACKS_MAX);
        assert_eq!(target[SQUARE_OWN_ATTACKS], 0);
        assert_eq!((target[SQUARE_ATTACKED], target[SQUARE_UNDEFENDED]), (1, 1));
        let types: Vec<_> = target[SQUARE_OPPONENT_ATTACKER_TYPES..][..14].to_vec();
        // 桂銀角飛金 (ID 3〜7) が利き、歩・香・玉と成駒は利かない。
        assert_eq!(types, [0, 0, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0]);
        // 5a (index 36) は後手から見て 5i (index 44)。
        assert_eq!(square(&row, 44)[SQUARE_FORK], 1);
        let block = &row[TOKEN_COUNT..TOKEN_COUNT + POSITION_FEATURES];
        assert_eq!(block, [1, 27, 28, 1, 16, 50]);
        Ok(())
    }

    #[test]
    fn forks_ignore_pawns_and_plies_to_draw_is_clamped() -> Result<()> {
        // 5e の先手の桂は 6c と 4c に利く。
        for (pieces, fork) in [("3p1p3", 0), ("3g1p3", 0), ("3g1s3", 1)] {
            let row = row(&format!("4k4/9/{pieces}/9/4N4/9/9/9/4K4 b - 1"), ALL)?;
            assert_eq!(square(&row, 40)[SQUARE_FORK], fork, "{pieces}");
        }
        for (ply, expected) in [(1, 50), (461, 50), (462, 50), (463, 49), (512, 0), (600, 0)] {
            let row = row(&format!("4k4/9/9/9/9/9/9/9/4K4 b - {ply}"), ALL)?;
            assert_eq!(row[TOKEN_COUNT + POSITION_PLIES_TO_DRAW], expected, "{ply}");
        }
        Ok(())
    }

    #[test]
    fn layouts_and_names_round_trip() -> Result<()> {
        let rules = PositionRules::default();
        for features in [
            TokenFeatures {
                attacks: true,
                position: None,
            },
            TokenFeatures {
                attacks: false,
                position: Some(rules),
            },
            ALL,
        ] {
            assert_eq!(TokenFeatures::from_name(features.name(), rules), Some(features));
            let sfen = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";
            let row = row(sfen, features)?;
            assert_eq!(row.len(), features.row_len());
            let mut position = Position::new();
            position.set_sfen(sfen)?;
            assert_eq!(row[..TOKEN_COUNT], tokens::encode(&position)?);
        }
        assert!(TokenFeatures::from_name("stm-tokens-v2", rules).is_none());
        let mut empty = [0; TOKEN_COUNT];
        let none = TokenFeatures {
            attacks: false,
            position: None,
        };
        assert!(encode_row(&Position::new(), none, &mut empty).is_err());
        Ok(())
    }

    fn fixture_cases() -> Vec<(&'static str, i32, EnteringKingRule)> {
        use EnteringKingRule::*;
        vec![
            ("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1", 512, Point27),
            (
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
                512,
                Point27,
            ),
            (
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2",
                320,
                Point24,
            ),
            (CROWDED, 512, Point27),
            ("k3R4/9/6B2/9/4sG3/3SGS3/3N1N3/9/4K4 b - 1", 512, None),
            ("4k4/9/3g1s3/9/4N4/9/9/9/4K4 b - 1", 512, TryRule),
            ("4k4/9/3p1p3/9/4N4/9/9/9/4K4 w - 1", 512, Point27H),
            ("4k4/9/3p1p3/9/4N4/9/9/9/4K4 b - 1", 512, Point24H),
            ("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL w - 1", 512, Point27H),
            ("lnsgkgsnl/7b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL w - 1", 512, Point27H),
            ("4k4/9/2+R3+B2/9/4p4/9/2+p+l+n+s3/9/4K4 b - 462", 512, Point27),
            ("4k4/9/2+r3+b2/9/4P4/9/9/9/4K4 w - 463", 512, Point24H),
            ("4k4/9/9/9/9/9/9/9/4K4 b 2r2b4g4s4n4l18p 512", 512, Point27),
            ("4k4/9/9/9/9/9/9/9/4K4 w 2R2B4G4S4N4L18P 600", 512, Point27),
            ("4k3l/4l4/4L4/9/4p4/9/4P4/9/L3K4 b - 30", 512, Point27),
            (
                "ln1g3nl/1r3kgs1/p1sppp1pp/2p3p2/1p5P1/2PP2P2/PPS1PPN1P/1B1R2SK1/LN1G1G2L w B 40",
                400,
                Point27,
            ),
        ]
    }

    fn fixture_json() -> Result<String> {
        let mut cases = Vec::new();
        for (sfen, max_game_ply, rule) in fixture_cases() {
            let features = TokenFeatures {
                attacks: true,
                position: Some(PositionRules {
                    max_game_ply,
                    entering_king_rule: rule,
                }),
            };
            let row = row(sfen, features)?;
            let hex: String = row.iter().map(|byte| format!("{byte:02x}")).collect();
            cases.push(serde_json::json!({
                "sfen": sfen,
                "max_game_ply": max_game_ply,
                "entering_king_rule": rule.to_usi(),
                "row": hex,
            }));
        }
        let document = serde_json::json!({
            "position_features": POSITION_FEATURES,
            "square_features": SQUARE_FEATURES,
            "cases": cases,
        });
        Ok(serde_json::to_string_pretty(&document)? + "\n")
    }

    /// 学習側の実装と照合する固定の行。`RSHOGI_DL_UPDATE_FIXTURES=1` で書き直す。
    #[test]
    fn cross_language_fixture_is_current() -> Result<()> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE);
        let expected = fixture_json()?;
        if std::env::var_os("RSHOGI_DL_UPDATE_FIXTURES").is_some() {
            std::fs::write(&path, &expected)?;
        }
        assert_eq!(std::fs::read_to_string(&path)?, expected);
        Ok(())
    }
}
