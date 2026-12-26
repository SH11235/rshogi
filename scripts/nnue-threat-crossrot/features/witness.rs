#[allow(dead_code)]
mod tools {
    include!("experiment.rs");
    fn play(p: &mut Position, m: &str) -> bool {
        if let Some(&mv) = legal(&p).iter().find(|x| x.to_usi() == m) {
            checked(p, mv);
            true
        } else {
            false
        }
    }
    fn mv(f: Square, t: Square) -> String {
        format!("{}{}", f.to_usi(), t.to_usi())
    }
    fn merged(p: &Position) -> (Vec<usize>, Vec<usize>) {
        let [a, b] = [
            p.piece_list().piece_list_fb(),
            p.piece_list().piece_list_fw(),
        ]
        .map(|list| {
            let mut vals = list
                .iter()
                .map(|bp| bp.value() as usize)
                .collect::<Vec<_>>();
            vals.sort();
            vals
        });
        (a, b)
    }
    fn test(p: &Position, path: &Vec<String>) -> bool {
        let us = p.side_to_move();
        let dir = if us == Color::Black { -1 } else { 1 };
        let cells = p
            .occupied()
            .iter()
            .filter(|&s| {
                let pc = p.piece_on(s);
                pc.color() == us && cls(pc) == 4
            })
            .collect::<Vec<_>>();
        for &a in &cells {
            for &b in &cells {
                if a.index().abs_diff(b.index()) != 9
                    || p.piece_on(a) == p.piece_on(b)
                    || !(1..=7).contains(&(a.index() % 9))
                    || p.attackers_to_c(a, us.opponent()).is_empty()
                {
                    continue;
                }
                let d = Square::from_u8((b.index() as i32 + dir) as u8).unwrap();
                let e = Square::from_u8((a.index() as i32 + dir) as u8).unwrap();
                if p.piece_on(d).is_some() || p.piece_on(e).is_some() {
                    continue;
                }
                let mut q = p.clone();
                if !play(&mut q, &mv(a, d)) {
                    continue;
                }
                for &m in legal(&q).iter() {
                    if m.is_drop() || m.is_promote() || q.piece_on(m.to()).is_some() {
                        continue;
                    }
                    let mut x = q.clone();
                    let mut y = q.clone();
                    let sx = [m.to_usi(), mv(d, e), mv(m.to(), m.from()), mv(e, a)];
                    let sy = [m.to_usi(), mv(b, a), mv(m.to(), m.from()), mv(d, b)];
                    if !sx.iter().all(|m| play(&mut x, m)) || !sy.iter().all(|m| play(&mut y, m)) {
                        continue;
                    }
                    assert_eq!(merged(&x), merged(&y));
                    assert_eq!(edges(&x), edges(&y));
                    assert_ne!(board(&x), board(&y));
                    if let Some(&take) = legal(&x).iter().find(|m| m.to() == a && !m.is_drop()) {
                        println!("position startpos moves {} {}", path.join(" "), mv(a, d));
                        println!(
                            "a {}\n{}\nb {}\n{}\ntake {}",
                            sx.join(" "),
                            x.to_sfen(),
                            sy.join(" "),
                            y.to_sfen(),
                            take.to_usi()
                        );
                        assert!(play(&mut x, &take.to_usi()));
                        assert!(play(&mut y, &take.to_usi()));
                        assert_ne!(merged(&x), merged(&y));
                        println!("{}\n{}", x.to_sfen(), y.to_sfen());
                        return true;
                    }
                }
            }
        }
        false
    }
    pub fn search() {
        init_bitboard_tables();
        for seed in 1..=300 {
            let mut p = Position::new();
            p.set_hirate();
            let mut path = vec![];
            let mut rng = seed * 123457;
            for _ in 0..200 {
                if test(&p, &path) {
                    return;
                }
                let l = legal(&p);
                if l.len() == 0 {
                    break;
                }
                let m = pick(&p, &l, &mut rng, true);
                path.push(m.to_usi());
                p.do_move(m, p.gives_check(m));
            }
        }
        panic!()
    }
}
fn main() {
    std::thread::Builder::new()
        .stack_size(1 << 24)
        .spawn(tools::search)
        .unwrap()
        .join()
        .unwrap()
}
