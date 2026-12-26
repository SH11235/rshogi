#[allow(dead_code)]
mod tools {
    include!("experiment.rs");
    fn mirror(s: usize) -> usize {
        (8 - s / 9) * 9 + s % 9
    }
    fn index(i: usize, b: usize, k: usize, shared: bool) -> usize {
        let hm = k >= 45;
        let bucket = if hm { mirror(k) } else { k };
        if let Some(r) = row(i, b) {
            if shared {
                return 73305 + r;
            }
            return 73305 + bucket * 648 + r - r % 81 + if hm { mirror(r % 81) } else { r % 81 };
        }
        let b = if b >= 1629 { b - 81 } else { b };
        let b = if hm && b >= 90 {
            let s = (b - 90) % 81;
            b - s + mirror(s)
        } else {
            b
        };
        bucket * 1629 + b
    }
    fn keys(p: &Position) -> [usize; 2] {
        [
            p.king_square(Color::Black).index(),
            p.king_square(Color::White).inverse().index(),
        ]
    }
    fn readplanes(p: &Position) -> [[Vec<usize>; 3]; 2] {
        let k = keys(p);
        let rows = from_list(p);
        [0, 1].map(|v| {
            let list = if v == 0 {
                p.piece_list().piece_list_fb()
            } else {
                p.piece_list().piece_list_fw()
            };
            let get = |shared| {
                let mut a = list
                    .iter()
                    .enumerate()
                    .map(|(i, b)| index(i, b.value() as usize, k[v], shared))
                    .collect::<Vec<_>>();
                a.sort();
                a
            };
            [rows[v].iter().cloned().collect(), get(true), get(false)]
        })
    }
    fn change(p: &mut Position, mv: Move, planes: &mut [[Vec<usize>; 3]; 2]) {
        let k = keys(p);
        let dirty = p.do_move(mv, p.gives_check(mv));
        let next = keys(p);
        let full = readplanes(p);
        for v in 0..2 {
            for m in 0..3 {
                if m != 0 && k[v] != next[v] {
                    planes[v][m] = full[v][m].clone();
                    continue;
                }
                for j in 0..dirty.dirty_num as usize {
                    let i = dirty.piece_no[j].0 as usize;
                    let convert = |b: usize| {
                        if m == 0 {
                            row(i, b)
                        } else {
                            Some(index(i, b, k[v], m == 1))
                        }
                    };
                    let a = dirty.changed_piece[j].old_piece;
                    let b = dirty.changed_piece[j].new_piece;
                    let (x, y) = if v == 0 { (a.fb, b.fb) } else { (a.fw, b.fw) };
                    let vec = &mut planes[v][m];
                    if let Some(r) = convert(x.value() as usize) {
                        let ind = vec.iter().position(|&n| n == r).unwrap();
                        vec.remove(ind);
                    }
                    if let Some(r) = convert(y.value() as usize) {
                        vec.push(r)
                    }
                    vec.sort()
                }
            }
        }
        assert_eq!(*planes, full, "{}", p.to_sfen())
    }
    pub fn verify() {
        init_bitboard_tables();
        let s = std::fs::read_to_string("witness.txt").unwrap();
        let lines = s.lines().collect::<Vec<_>>();
        let mut cases = [2, 4, 6, 7].map(|i| (lines[i], "-")).to_vec();
        let paths = std::fs::read_to_string("paths.tsv").unwrap();
        for line in paths.lines() {
            let mut fields = line.split('\t');
            cases.push((fields.nth(4).unwrap(), fields.next().unwrap()))
        }
        let mut p = Position::new();
        let mut planes = std::array::from_fn(|_| std::array::from_fn(|_| vec![]));
        let training = std::fs::read_to_string("train.tsv").unwrap();
        assert_eq!(training.lines().count(), cases.len());
        let mut replay = 0;
        for ((sfen, last), train) in cases.into_iter().zip(training.lines()) {
            if last == "-" {
                p.set_sfen(sfen).unwrap();
                planes = readplanes(&p)
            } else {
                let m = *legal(&p).iter().find(|m| m.to_usi() == last).unwrap();
                change(&mut p, m, &mut planes);
                replay += 1;
            }
            let mut parts = train.split('\t');
            assert_eq!(
                parts.next().unwrap().parse::<usize>().unwrap(),
                edges(&p).len()
            );
            for v in 0..2 {
                for m in 0..3 {
                    let t = parts
                        .next()
                        .unwrap()
                        .split(',')
                        .filter(|x| !x.is_empty())
                        .map(|x| x.parse::<usize>().unwrap())
                        .collect::<Vec<_>>();
                    assert_eq!(t, planes[v][m], "{} {} {} {}", sfen, last, v, m);
                }
            }
        }
        println!(
            "training/inference matched for {} samples, {} transitions, both views, 3 variants",
            training.lines().count(),
            replay
        )
    }
}
fn main() {
    std::thread::Builder::new()
        .stack_size(1 << 24)
        .spawn(tools::verify)
        .unwrap()
        .join()
        .unwrap()
}
