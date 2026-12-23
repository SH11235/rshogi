//! `NumaPolicy=auto` の配線を、実機の CPU を 2 つに分けた仮の topology で検証する。

use std::ptr::NonNull;

use super::*;
use crate::nnue::network_halfkp::halfkp_loader_fixture;
use crate::nnue::{NNUENetwork, get_network, init_nnue_from_bytes};
use crate::search::ContinuationHistories;
use crate::search::numa::{NumaNetwork, NumaTopology, current_affinity, parse_cpulist};
use crate::types::{Piece, Square};

const ARCH: &str = "Features=HalfKP(Friend)[125388->256x2],l2=32,l3=32";
const STACK_SIZE: usize = 64 * 1024 * 1024;

fn halves() -> (Vec<usize>, Vec<usize>) {
    let cpus = current_affinity().unwrap();
    let (first, second) = cpus.split_at(cpus.len() / 2);
    (first.to_vec(), second.to_vec())
}

fn fake_two_node_topology() -> NumaTopology {
    let (first, second) = halves();
    NumaTopology::from_nodes(vec![first, second])
}

/// このプロセスの全スレッドの CPU 集合。
fn thread_affinities() -> Vec<Vec<usize>> {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|task| std::fs::read_to_string(task.unwrap().path().join("status")).ok())
        .map(|status| {
            let line = status.lines().find(|l| l.starts_with("Cpus_allowed_list:")).unwrap();
            parse_cpulist(line.trim_start_matches("Cpus_allowed_list:")).unwrap()
        })
        .collect()
}

fn search_nodes(search: &mut Search) -> (u64, Move) {
    let mut pos = Position::new();
    pos.set_hirate();
    let limits = LimitsType {
        depth: 7,
        ..Default::default()
    };
    search.reset_flags();
    let result = search.go(&mut pos, limits, None::<fn(&SearchInfo)>);
    (result.nodes, result.best_move)
}

fn worker_network(worker: &SearchWorker) -> Option<NumaNetwork> {
    worker.numa_network.clone()
}

fn helper_networks(search: &Search) -> Vec<Option<NumaNetwork>> {
    search
        .thread_pool
        .helper_threads()
        .iter()
        .map(|thread| thread.with_worker(|worker| worker_network(worker)))
        .collect()
}

fn same(a: &Arc<NNUENetwork>, b: &Arc<NNUENetwork>) -> bool {
    Arc::ptr_eq(a, b)
}

fn check_numa_wiring() {
    if current_affinity().unwrap().len() < 2 {
        println!("skipped: 仮の 2 node を作るには使える CPU が 2 つ以上必要");
        return;
    }
    init_nnue_from_bytes(&halfkp_loader_fixture(256, ARCH)).unwrap();
    let global = get_network().unwrap();

    // none: 状態も写しも作らず、helper も写しを持たない。
    let mut plain = Search::new_with_eval_hash(16, 1);
    plain.set_num_threads(2);
    assert!(plain.set_numa_policy(NumaPolicy::None).is_none());
    assert!(plain.prepare_numa_networks().is_none());
    assert!(plain.numa.is_none());
    assert!(helper_networks(&plain).iter().all(Option::is_none));
    plain.set_num_threads(1);
    let expected = search_nodes(&mut plain);
    assert!(plain.numa.is_none());
    assert!(worker_network(plain.worker.as_ref().unwrap()).is_none());

    // 2 node・2 スレッド: main は node 0、helper は node 1 の写しを読む。
    let all_cpus = current_affinity().unwrap();
    let (_, second_node) = halves();
    let mut numa = Search::new_with_eval_hash(16, 1);
    numa.set_num_threads(2);
    numa.enable_numa(fake_two_node_topology());
    assert!(numa.prepare_numa_networks().is_none(), "固定と写しの作成に成功する");
    assert!(thread_affinities().contains(&second_node), "helper は node 1 に固定される");
    let replicas = numa.numa.as_ref().unwrap().replicas.as_ref().unwrap();
    assert!(same(&replicas.source, &global));
    let main_replica = replicas.for_thread(0).unwrap();
    let helper_replica = helper_networks(&numa)[0].clone().unwrap();
    assert!(!same(&main_replica.local, &global));
    assert!(!same(&helper_replica.local, &global));
    assert!(!same(&main_replica.local, &helper_replica.local), "node ごとに別の写し");

    // go は呼んだスレッドを固定して探索し、抜けるときに元の CPU 集合へ戻す。
    search_nodes(&mut numa);
    assert_eq!(current_affinity().unwrap(), all_cpus);

    // 写しを作れなかったときの退避: helper は作り直さずに全 CPU へ固定し直す。
    let helper_id = numa.thread_pool.helper_threads()[0].id();
    numa.fall_back_to_shared_network();
    assert!(numa.numa.is_none());
    assert_eq!(numa.thread_pool.helper_threads()[0].id(), helper_id);
    assert!(helper_networks(&numa).iter().all(Option::is_none));
    assert!(thread_affinities().iter().all(|cpus| *cpus == all_cpus));
    numa.enable_numa(fake_two_node_topology());
    assert!(numa.prepare_numa_networks().is_none());

    // 1 スレッドの固定深さ探索は none と同じ木になる。
    numa.set_num_threads(1);
    numa.reset_to_fresh_state();
    numa.clear_eval_hash();
    assert!(helper_networks(&numa).is_empty());
    assert_eq!(search_nodes(&mut numa), expected);
    let main = worker_network(numa.worker.as_ref().unwrap()).unwrap();
    assert!(!same(&main.local, &global));

    // 評価関数を読み直すと、作り直す前でも古い写しは選ばれず、作り直すと新しい重みの写しになる。
    init_nnue_from_bytes(&halfkp_loader_fixture(256, ARCH)).unwrap();
    let reloaded = get_network().unwrap();
    assert!(!same(&reloaded, &global));
    let selected = NumaNetwork::select(Some(&main), Some(Arc::clone(&reloaded))).unwrap();
    assert!(same(&selected, &reloaded));
    assert!(numa.prepare_numa_networks().is_none());
    let main = worker_network(numa.worker.as_ref().unwrap()).unwrap();
    assert!(same(&main.source, &reloaded));
    numa.reset_to_fresh_state();
    numa.clear_eval_hash();
    assert_eq!(search_nodes(&mut numa), expected);

    // none に戻すと写しを捨て、helper も写しを持たず、どのスレッドも固定されない。
    numa.set_num_threads(2);
    assert!(numa.set_numa_policy(NumaPolicy::None).is_none());
    assert!(numa.numa.is_none());
    assert!(worker_network(numa.worker.as_ref().unwrap()).is_none());
    assert!(helper_networks(&numa).iter().all(Option::is_none));
    assert!(thread_affinities().iter().all(|cpus| *cpus == all_cpus));

    check_shared_continuation(plain, expected);
}

/// main、helper 1、helper 2、… の順に、各 worker が読む継続履歴。
fn continuation_tables(search: &mut Search) -> Vec<Arc<ContinuationHistories>> {
    let tables = |worker: &mut SearchWorker| {
        let tables = Arc::clone(&worker.history.get_mut().continuation_history);
        let sentinel = NonNull::from(tables[0][0].get_table(Piece::NONE, Square::SQ_11));
        assert_eq!(worker.cont_history_sentinel, sentinel);
        tables
    };
    let main = tables(search.worker.as_mut().unwrap());
    let helpers = search.thread_pool.helper_threads().iter();
    std::iter::once(main).chain(helpers.map(|t| t.with_worker(tables))).collect()
}

fn is_cleared(tables: &ContinuationHistories) -> bool {
    let init = SearchTuneParams::DEFAULT.continuation_history_init as i16;
    let pieces = || {
        [
            Piece::NONE,
            Piece::B_PAWN,
            Piece::W_PAWN,
            Piece::B_GOLD,
            Piece::W_ROOK,
        ]
        .into_iter()
    };
    tables.iter().flatten().all(|table| {
        pieces().all(|prev| {
            Square::all().all(|prev_to| {
                let row = table.get_table(prev, prev_to);
                pieces().all(|pc| Square::all().all(|to| row.get(pc, to) == init))
            })
        })
    })
}

fn check_shared_continuation(mut search: Search, single_thread: (u64, Move)) {
    let all_cpus = current_affinity().unwrap();
    let (_, second) = halves();
    search.set_num_threads(4);
    search_nodes(&mut search);
    let private = continuation_tables(&mut search);
    assert!((1..4).all(|i| !Arc::ptr_eq(&private[0], &private[i])));
    drop(private);

    // 2 つの L3 に 2 本ずつ。L3 の中では共有し、またいでは共有しない。重みの写しは作らない。
    search.enable_shared_continuation(fake_two_node_topology());
    assert!(search.prepare_numa_networks().is_none());
    assert!(thread_affinities().contains(&second));
    search_nodes(&mut search);
    assert_eq!(current_affinity().unwrap(), all_cpus);
    assert!(helper_networks(&search).iter().all(Option::is_none));
    let shared = continuation_tables(&mut search);
    assert!(Arc::ptr_eq(&shared[0], &shared[1]));
    assert!(Arc::ptr_eq(&shared[2], &shared[3]));
    assert!(!Arc::ptr_eq(&shared[0], &shared[2]));
    assert!(!is_cleared(&shared[0]));
    search.clear_for_new_game();
    assert!(shared.iter().all(|tables| is_cleared(tables)));
    drop(shared);

    // 1 スレッドに減らすと main だけの表になり、共有しない設定と同じ木になる。
    search.set_num_threads(1);
    search.reset_to_fresh_state();
    search.clear_eval_hash();
    assert_eq!(search_nodes(&mut search), single_thread);

    // 無効に戻すと固定も共有もなくなる。
    search.set_num_threads(4);
    assert!(search.set_shared_continuation_history(false).is_none());
    assert!(thread_affinities().iter().all(|cpus| *cpus == all_cpus));
    let private = continuation_tables(&mut search);
    assert!((1..4).all(|i| !Arc::ptr_eq(&private[0], &private[i])));
}

#[test]
fn numa_auto_replicates_per_node_and_matches_none() {
    const CHILD: &str = "RSHOGI_NUMA_SEARCH_CHILD";
    if std::env::var_os(CHILD).is_some() {
        std::thread::Builder::new()
            .stack_size(STACK_SIZE)
            .spawn(check_numa_wiring)
            .unwrap()
            .join()
            .unwrap();
        return;
    }
    // グローバル NNUE のロードと CPU 固定を他の並列テストから隔離する。
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            concat!(module_path!(), "::numa_auto_replicates_per_node_and_matches_none")
                .strip_prefix("rshogi_core::")
                .unwrap(),
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
