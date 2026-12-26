use super::*;
use std::ops::ControlFlow::{Break, Continue};

fn run(g: &Graph) -> Result<Solution> {
    solve(g, &mut |_| Continue(()))
}

// 閾値ごとに全状態を走査する。相手の非王手を許す回数を外側で増やし、
// その回数内に収まる最大集合を内側で上から削る。
fn reference(g: &Graph) -> Vec<i32> {
    let mut levels = g.win.to_vec();
    levels.extend(g.leaf.iter().filter(|&&x| x != NO_LEAF).map(|x| x.abs()));
    levels.sort_unstable();
    levels.dedup();
    let mut result = vec![0; g.nodes];
    for level in levels.into_iter().filter(|&l| l > 0) {
        let mut won = 0u32;
        loop {
            let mut safe = 0u32;
            for v in 0..g.nodes {
                for turn in 0..2 {
                    if g.win[g.white[v] as usize ^ turn] >= level {
                        safe |= 1 << (2 * v + turn);
                    }
                }
            }
            loop {
                let mut next = 0;
                for v in 0..g.nodes {
                    let leaf = g.leaf[v];
                    let moves = g.edges(v);
                    if moves.is_empty() && leaf == NO_LEAF {
                        continue;
                    }
                    if leaf >= level || moves.iter().any(|&e| safe & (2 << (2 * node(e))) != 0) {
                        next |= 1 << (2 * v);
                    }
                    if leaf <= -level
                        && moves.iter().all(|&e| {
                            let dest = 1 << (2 * node(e));
                            (if e & CHECK != 0 { safe } else { won }) & dest != 0
                        })
                    {
                        next |= 2 << (2 * v);
                    }
                }
                if next == safe {
                    break;
                }
                safe = next;
            }
            if safe == won {
                break;
            }
            won = safe;
        }
        for (v, x) in result.iter_mut().enumerate() {
            match (won >> (2 * v)) & 3 {
                0 => (),
                1 => *x = level,
                2 => *x = -level,
                _ => panic!("双方が勝ち"),
            }
        }
    }
    result
}

fn closure(mut reach: [u32; 20], n: usize) -> [u32; 20] {
    for k in 0..n {
        for v in 0..n {
            if reach[v] & (1 << k) != 0 {
                reach[v] |= reach[k];
            }
        }
    }
    reach
}

fn mutual(g: &Graph) -> Vec<u32> {
    let mut edges = [0; 20];
    for (v, row) in edges.iter_mut().enumerate().take(g.nodes) {
        for &e in g.edges(v) {
            if e & CHECK != 0 {
                *row |= 1 << node(e);
            }
        }
    }
    let reach = closure(edges, g.nodes);
    (0..g.nodes as u32).filter(|&v| reach[v as usize] & (1 << v) != 0).collect()
}

fn verify(g: &Graph, sol: &Solution) {
    let mut all = [0; 20];
    let mut checking = [0; 20];
    let mut quiet = [0; 20];
    for v in 0..g.nodes {
        let x = sol.value[v];
        let moves = g.edges(v);
        match sol.choice[v] {
            NO_MOVE => assert!(moves.is_empty() && g.leaf[v] == NO_LEAF && x == 0),
            LEAF => assert_eq!(x, g.leaf[v]),
            j => assert_eq!(x, -sol.value[node(moves[j as usize])]),
        }
        assert!(x >= g.leaf[v]);
        for (j, &e) in moves.iter().enumerate() {
            let w = node(e);
            assert!(x >= -sol.value[w]);
            if sol.choice[v] == j as u32 {
                all[2 * v] |= 2 << (2 * w);
                if e & CHECK != 0 {
                    checking[2 * v] |= 2 << (2 * w);
                }
            }
            all[2 * v + 1] |= 1 << (2 * w);
            checking[2 * v + 1] |= 1 << (2 * w);
            if e & CHECK == 0 {
                quiet[2 * v + 1] |= 1 << (2 * w);
            }
        }
    }
    let reach = closure(all, 2 * g.nodes);
    let checks = closure(checking, 2 * g.nodes);
    for v in 0..g.nodes {
        let s = 2 * v;
        let x = sol.value[v];
        // 約束は相手の手で改善することしかないので、循環上の各始点を調べれば足りる。
        if x > -g.win[usize::from(!g.white[v])] {
            assert_eq!(checks[s] & (1 << s), 0, "反則 {v} {g:?} {sol:?}");
        }
        if x > g.win[g.white[v] as usize] {
            assert_eq!(reach[s] & (1 << s), 0);
        }
        if x > 0 {
            for (t, &q) in quiet.iter().enumerate() {
                assert!(q & (1 << s) == 0 || reach[s] & (1 << t) == 0, "千日手 {v} {g:?} {sol:?}");
            }
        }
    }
}

fn kept_code(choice: u32) -> u16 {
    match choice {
        LEAF => KEPT_LEAF,
        NO_MOVE => KEPT_NONE,
        j => j as u16,
    }
}

#[test]
fn random_values_and_guarantees() {
    let mut seed = 0x62ca_7f09_3321_45bau64;
    let mut rand = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize % n
    };
    let mut valid = 0;
    for case in 0..10_000 {
        let n = 2 + rand(9);
        let draw = [0, 0, -23, 37][case % 4];
        let mut rows = vec![Vec::new(); n];
        for (v, row) in rows.iter_mut().enumerate() {
            for _ in 0..rand(4) {
                let w = if draw == 0 {
                    (v + 1 + rand(n - 1)) % n
                } else {
                    2 * rand((n + v % 2) / 2) + 1 - v % 2
                };
                row.push((w, rand(5) < 3 && (case % 3 == 0 || v < w)));
            }
        }
        let mut g = Graph::new(n, rows.iter().map(Vec::len).sum(), draw).unwrap();
        for (v, row) in rows.into_iter().enumerate() {
            let x = [0, -1, 1, -80, 80, -MATE, MATE, -32001, 32001][rand(9)];
            let leaf = (case % 5 != 0 && rand(2) == 0)
                .then_some(x - if v % 2 == 0 { draw } else { -draw });
            g.push(v % 2 == 0, leaf, row.into_iter().map(|(w, c)| (w as u32, c))).unwrap();
        }
        let bad = mutual(&g);
        if !bad.is_empty() {
            assert!(matches!(run(&g),Err(Error::MutualCheck { nodes, .. }) if nodes == bad));
            continue;
        }
        valid += 1;
        let sol = run(&g).unwrap_or_else(|e| panic!("{case}: {e} {g:?}"));
        assert_eq!(sol.value, reference(&g), "{g:?}");
        verify(&g, &sol);

        // どんな手を残すよう頼んでも値と保証は変わらず、できた解の手を頼めば全部残る。
        let kept = |choice: &[u32]| choice.iter().map(|&c| kept_code(c)).collect::<Vec<_>>();
        g.kept = kept(&sol.choice);
        assert_eq!(run(&g).unwrap(), sol, "{g:?}");
        g.kept = (0..n)
            .map(|v| match rand(g.edges(v).len() + 2) {
                0 => KEPT_NONE,
                1 => KEPT_LEAF,
                j => (j - 2) as u16,
            })
            .collect();
        let other = run(&g).unwrap();
        assert_eq!(other.value, sol.value);
        verify(&g, &other);
        g.kept = kept(&other.choice);
        assert_eq!(run(&g).unwrap(), other, "{g:?}");
    }
    assert!(valid > 6_000, "{valid}");
}

#[test]
fn invalid_graph_and_cancellation() {
    let mut g = Graph::new(1, 1, 25).unwrap();
    assert!(run(&g).is_err());
    assert!(g.push(true, None, [(2, false)]).is_err());
    g.push(true, None, [(0, false)]).unwrap();
    assert!(run(&g).is_err());
    assert!(run(&Graph::new(0, 0, 0).unwrap()).unwrap().choice.is_empty());

    // 局面が多いと、1 つの段の途中でも止められる。
    let n = 65537;
    let mut g = Graph::new(n, 0, 0).unwrap();
    for _ in 0..n {
        g.push(true, None, []).unwrap();
    }
    let result = solve(&g, &mut |now| {
        assert_eq!(now.phase, Phase::Solve);
        if now.done > 0 && now.total == 0 {
            Break(())
        } else {
            Continue(())
        }
    });
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[test]
fn equal_moves_prefer_short_wins_and_long_losses() {
    let mut g = Graph::new(6, 7, 0).unwrap();
    g.push(true, None, [(1, false), (3, false)]).unwrap();
    g.push(false, None, [(2, false)]).unwrap();
    g.push(true, None, [(3, false)]).unwrap();
    g.push(false, Some(-50), []).unwrap();
    g.push(false, None, [(5, false), (2, false)]).unwrap();
    g.push(true, Some(50), [(3, false)]).unwrap();
    let sol = run(&g).unwrap();
    assert_eq!(sol.value, [50, -50, 50, -50, -50, 50]);
    assert_eq!((sol.choice[0], sol.choice[4]), (1, 1));
    verify(&g, &sol);
}

#[test]
fn kept_moves_stay_unless_they_only_go_around() {
    // 0 → 1 → 2 → 3 → 0 は値 50 のまま回り続けるので、0 と 2 のどちらかは葉へ抜ける。
    let mut g = Graph::new(4, 4, 0).unwrap();
    for (black, leaf, to) in [
        (true, Some(50), 1),
        (false, None, 2),
        (true, Some(50), 3),
        (false, None, 0),
    ] {
        g.push(black, leaf, [(to, false)]).unwrap();
        g.keep(0).unwrap();
    }
    let sol = run(&g).unwrap();
    assert_eq!(sol.value, [50, -50, 50, -50]);
    assert_eq!(sol.choice, [LEAF, 0, 0, 0]);
    verify(&g, &sol);
}

/// 王手を続けると反則になる側でも、元の手が王手でなければ残る。
#[test]
fn a_checking_side_keeps_an_original_quiet_move() {
    for (kept, choice) in [(0, 1), (1, 1), (2, 2)] {
        let mut g = Graph::new(4, 4, 0).unwrap();
        g.push(true, None, [(1, true), (2, false), (3, false)]).unwrap();
        g.keep(kept).unwrap();
        g.push(false, None, [(0, false)]).unwrap();
        g.keep(0).unwrap();
        for _ in 0..2 {
            g.push(false, Some(0), []).unwrap();
            g.keep(LEAF).unwrap();
        }
        let sol = run(&g).unwrap();
        assert_eq!((sol.value[0], sol.choice[0]), (0, choice));
        verify(&g, &sol);
    }
}
