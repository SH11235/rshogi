//! MultiPV（候補手複数探索）のテスト

use crate::search::types::{RootMove, RootMoves};
use crate::types::{Move, Value};
use std::thread;

/// SearchWorkerが大きなスタックを消費するため、統合テストは大きめのスタックで実行
const STACK_SIZE: usize = 64 * 1024 * 1024; // 64MB

fn run_with_large_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(f)
        .expect("failed to spawn test thread with large stack")
        .join()
        .expect("test thread panicked")
}

#[test]
fn root_sort_preserves_stable_order_and_range_boundaries() {
    for len in [0, 1, 2, 32, 256, 600, 1024] {
        let source: Vec<_> = (0..len)
            .map(|i| {
                let mut root = RootMove::new(Move::from_usi("7g7f").unwrap());
                root.score = Value::new((i * 37 % 11) as i32 - 5);
                root.previous_score = Value::new((i * 13 % 3) as i32 - 1);
                // 同じscore/previous_scoreの候補も区別するための識別値。
                root.sel_depth = i as i32;
                root
            })
            .collect();
        for (start, end) in [(0, len), (len / 2, len), (0, 0), (len, len + 1)] {
            let mut expected = source.clone();
            if start < end && end <= len {
                expected[start..end].sort_by_key(|root| {
                    std::cmp::Reverse((root.score.raw(), root.previous_score.raw()))
                });
            }
            let ids =
                |roots: &[RootMove]| roots.iter().map(|root| root.sel_depth).collect::<Vec<_>>();
            let mut roots = RootMoves::from_vec(source.clone());
            roots.stable_sort_range(start, end);
            assert_eq!(ids(roots.as_slice()), ids(&expected), "len={len} range={start}..{end}");
            // 整列済みで再度呼んでも同点順序と範囲外が変わらない。
            roots.stable_sort_range(start, end);
            assert_eq!(ids(roots.as_slice()), ids(&expected));
            if start == 0 && end == len {
                let mut roots = RootMoves::from_vec(source.clone());
                roots.sort();
                roots.sort();
                assert_eq!(ids(roots.as_slice()), ids(&expected));
            }
        }
    }
}

/// 合法手数を超えるMultiPV値がクランプされることを確認
#[test]
fn test_multi_pv_clamped_to_legal_moves_integration() {
    // NNUE 未ロードでも探索できるよう material 評価を有効化 (guard が終了時に復元)
    let guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);

    use crate::position::Position;
    use crate::search::LimitsType;
    use crate::search::engine::{Search, SearchInfo};

    run_with_large_stack(|| {
        let mut search = Search::new(16);
        let mut pos = Position::new();
        pos.set_hirate();

        let limits = LimitsType {
            depth: 1,
            multi_pv: 100, // 合法手数（平手初期局面は30手程度）より多い
            ..Default::default()
        };

        let mut infos = Vec::new();
        search.go(
            &mut pos,
            limits,
            Some(|info: &SearchInfo| {
                if info.depth == 1 {
                    infos.push(info.clone());
                }
            }),
        );

        // 合法手数でクランプされるので、100は出力されない
        let max_multipv = infos.iter().map(|info| info.multi_pv).max().unwrap_or(0);

        assert!(max_multipv < 100, "合法手数でクランプされる。最大MultiPV: {max_multipv}");
        assert!(
            max_multipv >= 10,
            "平手初期局面なので少なくとも10手以上の合法手がある。実際: {max_multipv}"
        );

        // 全てのmultipv値が連続していることを確認
        let mut multipv_values: Vec<usize> = infos.iter().map(|info| info.multi_pv).collect();
        multipv_values.sort();
        multipv_values.dedup();

        for (i, &value) in multipv_values.iter().enumerate() {
            assert_eq!(value, i + 1, "multipv値が1から連続している");
        }
    });

    drop(guard);
}

/// MultiPV出力がスコア降順で並ぶことを確認
#[test]
fn test_multi_pv_scores_sorted_desc() {
    // NNUE 未ロードでも探索できるよう material 評価を有効化 (guard が終了時に復元)
    let guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);

    use crate::position::Position;
    use crate::search::LimitsType;
    use crate::search::engine::{Search, SearchInfo};

    run_with_large_stack(|| {
        let mut search = Search::new(16);
        let mut pos = Position::new();
        pos.set_hirate();

        let limits = LimitsType {
            depth: 1,
            multi_pv: 3,
            ..Default::default()
        };

        let mut infos: Vec<SearchInfo> = Vec::new();
        search.go(
            &mut pos,
            limits,
            Some(|info: &SearchInfo| {
                if info.depth == 1 {
                    infos.push(info.clone());
                }
            }),
        );

        // multipv順にソートしてスコアが降順になっていることを確認
        infos.sort_by_key(|i| i.multi_pv);

        // 少なくとも2本以上のPVがある前提
        assert!(
            infos.len() >= 2,
            "MultiPV=3なので2本以上のinfo出力があるはず。実際: {}",
            infos.len()
        );

        for window in infos.windows(2) {
            let first = &window[0];
            let second = &window[1];
            assert!(
                first.score.raw() >= second.score.raw(),
                "multipv {} のスコア {} が multipv {} のスコア {} より小さい",
                first.multi_pv,
                first.score.raw(),
                second.multi_pv,
                second.score.raw()
            );
        }
    });

    drop(guard);
}
