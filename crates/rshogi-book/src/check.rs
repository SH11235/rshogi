//! 対局の設定で定跡の局面がどう引かれるかを、probe と同じ絞り込みで調べる。
//!
//! 配備の前に、設定 (評価値の下限・depth 下限・千日手の値) のせいで定跡が発動しない局面や、
//! 過去の局面へ戻っても定跡が選びうる手を数えるために使う。

use rshogi_core::position::Position;
use rshogi_core::types::Color;

use crate::probe::{
    BookOptions, BookRng, BookValueTieBreak, apply_limits, apply_narrow_book, find_candidates,
    select_value_index,
};
use crate::reader::Book;

/// probe が選びうる 1 手。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookChoice {
    /// USI 文字列 (root 局面の座標系)。
    pub move_usi: String,
    /// 定跡の値 (手番の側から見た値)。
    pub value: i32,
}

/// 1 局面の検査結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookPositionCheck {
    /// 合法な定跡手の数。
    pub legal_moves: usize,
    /// 合法な定跡手の値の最大 (合法な手が無ければ `None`)。
    pub best_value: Option<i32>,
    /// 局面の履歴が無いとき (千日手の判定が働かないとき) に probe が選びうる手。
    pub choices: Vec<BookChoice>,
    /// 手番の側の千日手の値 (`DrawValueBlack` / `DrawValueWhite`)。
    pub draw_value: i32,
}

impl BookPositionCheck {
    /// 定跡に合法な手があるのに、設定のせいで 1 手も選ばれない。
    pub fn suppressed(&self) -> bool {
        self.legal_moves > 0 && self.choices.is_empty()
    }

    /// 過去の局面へ戻る手でも外されずに選ばれうる手。
    ///
    /// probe は値が千日手の値より良い手だけを繰り返しとして外すので、値が千日手の値以下の手は
    /// 局面が戻っても指す。
    pub fn repeatable_choices(&self) -> impl Iterator<Item = &BookChoice> {
        self.choices.iter().filter(|c| c.value <= self.draw_value)
    }
}

/// 乱数を引かない選び方 (`BookValueTieBreak::Count` / `Depth`) にだけ渡す。
struct NoRng;

impl BookRng for NoRng {
    fn rand_below(&mut self, _n: u64) -> u64 {
        0
    }
}

/// `position` を `books` で引き、probe が選びうる手を返す。局面が定跡に無ければ `None`。
///
/// `USI_OwnBook`・`BookMoves`・BookExploreFile は見ない (局面の手数と総合スイッチは呼び出し側で扱う)。
pub fn check_position(
    books: &[Book],
    position: &Position,
    options: &BookOptions,
) -> Option<BookPositionCheck> {
    let mut candidates = find_candidates(books, position, options.flipped_book, &mut |_, _| {})?;
    let legal_moves = candidates.len();
    let best_value = candidates.iter().map(|c| c.value).max();
    let draw_value = if position.side_to_move() == Color::Black {
        options.draw_value_black
    } else {
        options.draw_value_white
    };
    let mut choices = Vec::new();
    if apply_limits(position, options, &mut candidates, None, &mut |_| {}) {
        if options.select_value {
            if options.value_tie_break == BookValueTieBreak::Random {
                let best = candidates.iter().map(|c| c.value).max().unwrap_or(0);
                candidates.retain(|c| c.value == best);
            } else {
                let idx = select_value_index(&candidates, options.value_tie_break, &mut NoRng);
                candidates = vec![candidates.swap_remove(idx)];
            }
        } else {
            apply_narrow_book(options, &mut candidates, &mut |_| {});
            // 採択回数比例の抽選では、回数 0 の手は他に回数のある手がある限り選ばれない。
            if options.consider_move_count && candidates.iter().any(|c| c.move_count > 0) {
                candidates.retain(|c| c.move_count > 0);
            }
        }
        choices = candidates
            .into_iter()
            .map(|c| BookChoice {
                move_usi: c.move_usi,
                value: c.value,
            })
            .collect();
    }
    Some(BookPositionCheck {
        legal_moves,
        best_value,
        choices,
        draw_value,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIRATE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";
    const HIRATE_WHITE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2";

    /// 自前の定跡の書き出しと同じ形 (main・alt は値 100・深さ 0、bench は −30000)。
    fn exported_book() -> Book {
        let text = format!(
            "#YANEURAOU-DB2016 1.00\nsfen {HIRATE}\n7g7f none 100 0 2\n2g2f none 100 0 1\n5g5f none -30000 0 0\nsfen {HIRATE_WHITE}\n3c3d none 100 0 2\n8c8d none -30000 0 0\n"
        );
        Book::from_reader(text.as_bytes(), false).unwrap()
    }

    fn pos(sfen: &str) -> Position {
        let mut p = Position::new();
        p.set_sfen(sfen).unwrap();
        p
    }

    fn check(options: &BookOptions, sfen: &str) -> BookPositionCheck {
        check_position(std::slice::from_ref(&exported_book()), &pos(sfen), options).unwrap()
    }

    fn deployed() -> BookOptions {
        BookOptions {
            flipped_book: false,
            select_value: true,
            eval_black_limit: 100,
            eval_white_limit: -80,
            draw_value_black: -70,
            draw_value_white: 70,
            ..Default::default()
        }
    }

    #[test]
    fn deployed_settings_fire_and_do_not_repeat() {
        for sfen in [HIRATE, HIRATE_WHITE] {
            let result = check(&deployed(), sfen);
            assert!(!result.suppressed(), "{sfen}");
            assert_eq!(result.repeatable_choices().count(), 0, "{sfen}");
        }
        let result = check(&deployed(), HIRATE);
        assert_eq!(result.legal_moves, 3);
        assert_eq!(result.best_value, Some(100));
        assert_eq!(
            result.choices,
            vec![BookChoice {
                move_usi: "7g7f".to_string(),
                value: 100
            }]
        );
    }

    #[test]
    fn eval_limit_above_exported_value_suppresses_that_side() {
        let options = BookOptions {
            eval_black_limit: 101,
            ..deployed()
        };
        assert!(check(&options, HIRATE).suppressed());
        assert!(!check(&options, HIRATE_WHITE).suppressed());
        let options = BookOptions {
            eval_white_limit: 101,
            ..deployed()
        };
        assert!(!check(&options, HIRATE).suppressed());
        assert!(check(&options, HIRATE_WHITE).suppressed());
    }

    #[test]
    fn depth_limit_suppresses_depth_zero_book() {
        for options in [
            BookOptions {
                depth_limit: 1,
                ..deployed()
            },
            BookOptions {
                depth_black_limit: Some(1),
                ..deployed()
            },
        ] {
            assert!(check(&options, HIRATE).suppressed());
        }
        let options = BookOptions {
            depth_white_limit: Some(1),
            ..deployed()
        };
        assert!(!check(&options, HIRATE).suppressed());
        assert!(check(&options, HIRATE_WHITE).suppressed());
    }

    #[test]
    fn draw_value_at_or_above_exported_value_keeps_repeating_moves() {
        let options = BookOptions {
            draw_value_black: 100,
            ..deployed()
        };
        let result = check(&options, HIRATE);
        assert_eq!(
            result.repeatable_choices().map(|c| c.move_usi.as_str()).collect::<Vec<_>>(),
            ["7g7f"]
        );
        assert_eq!(check(&options, HIRATE_WHITE).repeatable_choices().count(), 0);
        let options = BookOptions {
            draw_value_white: 100,
            ..deployed()
        };
        assert_eq!(check(&options, HIRATE).repeatable_choices().count(), 0);
        assert_eq!(check(&options, HIRATE_WHITE).repeatable_choices().count(), 1);
        let options = BookOptions {
            draw_value_black: 99,
            ..deployed()
        };
        assert_eq!(check(&options, HIRATE).repeatable_choices().count(), 0);
    }

    #[test]
    fn choices_follow_select_value_narrow_and_count() {
        let all = BookOptions {
            select_value: false,
            ..deployed()
        };
        let moves = |options: &BookOptions| {
            check(options, HIRATE)
                .choices
                .into_iter()
                .map(|c| c.move_usi)
                .collect::<Vec<_>>()
        };
        assert_eq!(moves(&all), ["7g7f", "2g2f"]);
        let random_tie = BookOptions {
            value_tie_break: BookValueTieBreak::Random,
            ..deployed()
        };
        assert_eq!(moves(&random_tie), ["7g7f", "2g2f"]);
        let low_limit = BookOptions {
            eval_black_limit: -30000,
            eval_diff: 40000,
            consider_move_count: true,
            ..all.clone()
        };
        assert_eq!(moves(&low_limit), ["7g7f", "2g2f"]);
    }

    #[test]
    fn missing_position_is_none() {
        let sfen = "lnsgkgsnl/1r5b1/ppppppppp/9/9/7P1/PPPPPPP1P/1B5R1/LNSGKGSNL w - 2";
        assert!(check_position(&[exported_book()], &pos(sfen), &deployed()).is_none());
    }
}
