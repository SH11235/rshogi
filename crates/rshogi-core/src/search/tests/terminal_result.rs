//! 合法手なしの敗北と、中断時の完了結果の整合性。
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::eval::EvalHash;
use crate::position::Position;
use crate::search::alpha_beta::SearchWorker;
use crate::search::types::NodeType;
use crate::search::{LimitsType, RootMoves, Search, SearchInfo, SearchTuneParams, TimeManagement};
use crate::tt::TranspositionTable;
use crate::types::{Bound, Move, Value};

fn on_large_stack(f: impl FnOnce() + Send + 'static) {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(f)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn terminal_without_check_is_loss() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        let mut pos = Position::new();
        pos.set_sfen("K8/8r/9/9/9/9/9/9/1r6k b - 1").unwrap();
        assert!(!pos.in_check());
        assert!(RootMoves::from_legal_moves(&pos, &[]).is_empty());
        let limits = LimitsType {
            depth: 1,
            ..Default::default()
        };
        let mut search = Search::new(1);
        let result = search.go(&mut pos, limits.clone(), None::<fn(&SearchInfo)>);
        assert_eq!(result.best_move, Move::NONE);
        assert_eq!(result.score, Value::mated_in(0));

        let mut worker = SearchWorker::new(
            Arc::new(TranspositionTable::new(1)),
            Arc::new(EvalHash::new(1)),
            0,
            0,
            SearchTuneParams::default(),
        );
        worker.prepare_search(&limits);
        let mut tm =
            TimeManagement::new(Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let score = worker.search_node_wrapper::<{ NodeType::PV as u8 }>(
            &mut pos,
            1,
            -Value::INFINITE,
            Value::INFINITE,
            1,
            false,
            &limits,
            &mut tm,
        );
        assert_eq!(score, Value::mated_in(1));
    });
}

#[test]
fn partial_iteration_result_keeps_move_score_pv_and_bound_together() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        for nodes in (6_000..=22_000).step_by(8_000) {
            let mut pos = Position::new();
            pos.set_hirate();
            let limits = LimitsType {
                nodes,
                ..Default::default()
            };
            let mut infos = Vec::new();
            let result = Search::new(1).go(
                &mut pos,
                limits.clone(),
                Some(|info: &SearchInfo| infos.push(info.clone())),
            );
            assert!(result.score.raw().abs() < Value::INFINITE.raw());
            let (final_info, completed) = infos.split_last().unwrap();
            assert_eq!(result.best_move, final_info.pv[0]);
            assert_eq!(result.score, final_info.score);
            assert_eq!(result.bound, final_info.bound);
            assert_eq!(result.pv, final_info.pv);
            assert_eq!(result.ponder_move, final_info.pv.get(1).copied().unwrap_or(Move::NONE));
            // 完了した反復の info は窓の中で確定した値だけを出す。
            assert!(completed.iter().all(|info| info.bound == Bound::Exact));

            let completed = completed.last().unwrap();
            if result.best_move == completed.pv[0] {
                assert_eq!(result.score, completed.score);
                assert_eq!(result.pv, completed.pv);
            }
            let completed_only = Search::new(1).go(
                &mut pos,
                LimitsType {
                    return_completed_iteration: true,
                    ..limits
                },
                None::<fn(&SearchInfo)>,
            );
            assert_eq!(completed_only.pv, completed.pv);
            assert_eq!(completed_only.score, completed.score);
            assert_eq!(completed_only.bound, Bound::Exact);
        }
    });
}

#[test]
fn aspiration_abort_multipv_and_helpers_keep_valid_results() {
    let _guard = crate::eval::material::test_support::lock_material();
    crate::eval::set_material_level(crate::eval::MaterialLevel::Lv1);
    on_large_stack(|| {
        for threads in [1, 2] {
            for multi_pv in [1, 4] {
                let mut pos = Position::new();
                pos.set_hirate();
                let mut search = Search::new(1);
                search.set_num_threads(threads);
                // ノード数の上限は全スレッドの合計で効くので、補助スレッドだけで使い切ると主スレッドが
                // 1 反復も終えずに止まる。補助スレッドがあるときは、主スレッドの反復の完了を見て止める。
                let stop = search.stop_flag();
                let mut infos = Vec::new();
                let result = search.go(
                    &mut pos,
                    LimitsType {
                        nodes: if threads == 1 { 8_000 } else { 0 },
                        multi_pv,
                        ..Default::default()
                    },
                    Some(|info: &SearchInfo| {
                        infos.push(info.clone());
                        if threads > 1 && info.depth == 3 && info.multi_pv == multi_pv {
                            stop.store(true, Ordering::SeqCst);
                        }
                    }),
                );
                assert!(result.depth > 0);
                assert!(result.score.raw().abs() < Value::INFINITE.raw());
                let final_info = infos.last().unwrap();
                assert_eq!(result.best_move, final_info.pv[0]);
                assert_eq!(result.score, final_info.score);
                assert_eq!(result.depth, final_info.depth);
                if threads == 1 {
                    let completed = infos[..infos.len() - 1]
                        .iter()
                        .rev()
                        .find(|info| info.multi_pv == 1)
                        .unwrap();
                    assert_eq!(result.depth, completed.depth);
                    assert_eq!(result.score, completed.score);
                    assert_eq!(final_info.pv, completed.pv);
                }
                assert_eq!(result.pv, final_info.pv);
                for info in &infos {
                    let mut replay = pos.clone();
                    for &mv in &info.pv {
                        let mut legal = crate::movegen::MoveList::new();
                        crate::movegen::generate_legal_all_with_pass(&replay, &mut legal);
                        assert!(legal.as_slice().contains(&mv));
                        let check = replay.gives_check(mv);
                        replay.do_move(mv, check);
                    }
                }
            }
        }
    });
}
