use super::{Arc, Game, NONE, Step, solve};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use rshogi_book_file::solve as file;
use std::ops::ControlFlow;

struct Doubled {
    moves: Vec<Vec<(u32, bool)>>,
    leaf: Vec<Option<i32>>,
    draw: i32,
}

impl Game for Doubled {
    fn vertices(&self) -> usize {
        self.moves.len() * 2
    }
    fn own(&self, s: usize) -> bool {
        s % 2 == 0
    }
    fn degree(&self, s: usize) -> usize {
        self.moves[s / 2].len() + usize::from(self.leaf[s / 2].is_some())
    }
    fn arc(&self, s: usize, j: usize) -> Arc {
        if let Some(&(w, check)) = self.moves[s / 2].get(j) {
            Arc {
                to: 2 * w + 1 - (s % 2) as u32,
                leaf: 0,
                step: if check { Step::Check } else { Step::Quiet },
            }
        } else {
            let x = self.leaf[s / 2].unwrap();
            Arc {
                to: NONE,
                leaf: (if self.own(s) { x } else { -x }) - self.draw,
                step: Step::Quiet,
            }
        }
    }
    fn win(&self) -> [i32; 2] {
        [32000 - self.draw, 32000 + self.draw]
    }
}

/// 千日手の値が 0 なら、同じ値を手番を入れ替えた状態でも確かめる。
#[test]
fn matches_the_solver_of_book_files() {
    let mut rng = ChaCha8Rng::seed_from_u64(0xf10a_0431);
    for case in 0..5_000 {
        let draw = [0, -37, 0, 56, 0, -30000, 30000][case % 7];
        let n = rng.random_range(2..=10);
        let mut game = Doubled {
            moves: vec![vec![]; n],
            leaf: vec![None; n],
            draw,
        };
        for v in 0..n {
            if case % 4 != 0 && rng.random_bool(0.6) {
                game.leaf[v] = Some(rng.random_range(-300..=300));
            }
            for _ in 0..rng.random_range(0..=3) {
                let w = if draw == 0 {
                    (v + rng.random_range(1..n)) % n
                } else {
                    2 * rng.random_range(0..(n + v % 2) / 2) + 1 - v % 2
                };
                game.moves[v].push((w as u32, w > v && rng.random_bool(0.85)));
            }
        }
        if draw == 0 && n >= 3 {
            game.moves[0].push((2, false));
        }
        let mut graph = file::Graph::new(n, game.moves.iter().map(Vec::len).sum(), draw).unwrap();
        for v in 0..n {
            let leaf = game.leaf[v].map(|x| x - if v % 2 == 0 { draw } else { -draw });
            graph.push(v % 2 == 0, leaf, game.moves[v].iter().copied()).unwrap();
        }
        let expected = solve(&game).unwrap();
        let actual = file::solve(&graph, &mut |_| ControlFlow::Continue(())).unwrap();
        for v in 0..n {
            for turn in 0..2 {
                if draw != 0 && v % 2 != turn {
                    continue;
                }
                let x = expected.values[2 * v + turn];
                assert_eq!(
                    actual.value[v],
                    if turn == 0 { x } else { -x },
                    "case {case}, v={v}, turn={turn}, {graph:?}"
                );
            }
        }
    }
}
