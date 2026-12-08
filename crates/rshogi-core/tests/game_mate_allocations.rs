use std::alloc::System;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rshogi_core::mate::dfpn::{
    GameMateProof, GameMateResult, GameMateSolver, Instant, MateLimits, MateMode,
};
use rshogi_core::position::Position;
use tracking_allocator::{AllocationGroupId, AllocationRegistry, AllocationTracker, Allocator};

#[global_allocator]
static ALLOCATOR: Allocator<System> = Allocator::system();
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

struct Tracker;

impl AllocationTracker for Tracker {
    fn allocated(&self, _: usize, _: usize, _: usize, _: AllocationGroupId) {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
    }

    fn deallocated(
        &self,
        _: usize,
        _: usize,
        _: usize,
        _: AllocationGroupId,
        _: AllocationGroupId,
    ) {
    }
}

#[test]
fn leaf_mate_reuses_proof_and_verification_storage() {
    AllocationRegistry::set_global_tracker(Tracker).unwrap();
    let mut solver = GameMateSolver::new(1, MateMode::Speed).unwrap();
    let mut proof = GameMateProof::new(256);
    let stop = AtomicBool::new(false);
    for (sfen, nodes, plies) in [
        ("8k/6S2/7G1/9/9/9/9/9/K8 b G 1", 40, 1),
        ("8k/9/7Rg/9/9/9/9/p8/4K4 b p 2", 10000, 3),
    ] {
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        pos.try_reserve_move_history(GameMateSolver::MAX_LINE_PLY).unwrap();
        let limits = MateLimits { nodes, time_ms: 0 };
        for _ in 0..2 {
            ALLOCATIONS.store(0, Ordering::Relaxed);
            AllocationRegistry::enable_tracking();
            let result = solver.solve(&mut pos, &limits, &stop);
            AllocationRegistry::disable_tracking();
            assert!(matches!(result, GameMateResult::Mate(line) if line.len() == plies));
            assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);

            ALLOCATIONS.store(0, Ordering::Relaxed);
            AllocationRegistry::enable_tracking();
            let result = solver.solve_verified_from(
                &mut pos,
                &limits,
                &stop,
                Instant::now(),
                &mut proof,
                |_, _, _| true,
            );
            AllocationRegistry::disable_tracking();
            assert!(matches!(result, GameMateResult::Mate(line) if line.len() == plies));
            assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), 0);
        }
    }
}
