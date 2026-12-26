#[allow(dead_code)]
mod tools {
    include!("experiment.rs");
    pub fn verify() {
        init_bitboard_tables();
        let data = std::fs::read_to_string("seeds.tsv").unwrap();
        let rows = data
            .lines()
            .filter_map(|line| line.strip_prefix("sample\t"))
            .collect::<Vec<_>>();
        let mut count = 0;
        let mut d = 0;
        let mut e = 0;
        let mut n = 0;
        let mut cut = vec![];
        let mut p = Position::new();
        for (j, w) in rows.windows(2).enumerate() {
            p.set_sfen(w[0]).unwrap();
            let old = board(&p);
            let prev = edges(&p);
            let mut found = false;
            for &m in legal(&p).iter() {
                p.do_move(m, p.gives_check(m));
                if p.to_sfen().rsplit_once(' ').unwrap().0 == w[1].rsplit_once(' ').unwrap().0 {
                    let new = board(&p);
                    let next = edges(&p);
                    let delta = old[0].symmetric_difference(&new[0]).count();
                    d += delta;
                    n += (delta != 0) as usize;
                    e += prev.symmetric_difference(&next).count();
                    count += 1;
                    found = true;
                    break;
                }
                p.undo_move(m)
            }
            if !found {
                cut.push(j)
            }
        }
        println!(
            "sample.psv adjacent: legal {} out of {} (breaks after zero-based {:?}), residual {} operations over {} nonzero moves, threat {} operations",
            count,
            rows.len() - 1,
            cut,
            d,
            n,
            e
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
