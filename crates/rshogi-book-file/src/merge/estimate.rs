use super::*;
use crate::book::Layout;

/// 抜き取った合法手のうち、定跡内に進む手、伝播値が合う手、値の無い手の数。
#[derive(Default, Clone, Copy, Debug)]
pub struct Sample {
    /// 抜き取った行数。
    pub rows: u64,
    /// 定跡内に進む手の数。
    pub inside: u64,
    /// 行き先から求めた値と同じか、1 低い手の数。
    pub matched: u64,
    /// 値が書かれていない ([`Row::scored`]) ので、0 として計算する手の数。定跡の中へ進む手は、値が行き先の局面から
    /// 決まるので数えない。
    pub unscored: u64,
}
impl Sample {
    /// 一致率。定跡内に進む手が無ければ判定できない。
    pub fn ratio(self) -> Option<f64> {
        (self.inside != 0).then_some(self.matched as f64 / self.inside as f64)
    }
}

/// ファイルを等間隔に区切って局面を抜き取る。全体が同じ draw で解かれたことの証明には使えない。
pub fn sample<S: ReadAt>(
    book: &BookFile<S>,
    draw: i32,
    positions: usize,
    obs: &mut Observer<'_>,
) -> Result<Sample> {
    validate(draw, obs)?;
    let mut result = Sample::default();
    let mut pos = Position::new();
    let mut child_pos = Position::new();
    let span = match book.layout() {
        Layout::Db(_) => book.size(),
        Layout::Ybb(y) => y.positions,
    };
    let blocks = positions.div_ceil(16).min(16).min(book.size().div_ceil(64 << 10) as usize);
    let mut done = 0;
    for b in 0..blocks {
        let start = span / blocks as u64 * b as u64;
        let mut entries = book.entries_from(start);
        let mut e = Entry::default();
        for _ in 0..positions / blocks + usize::from(b < positions % blocks) {
            if !entries.read(&mut e)? {
                break;
            }
            report(obs, Phase::Link, done, positions as u64)?;
            done += 1;
            let board = e.key.board()?;
            board.set_position(&mut pos)?;
            for row in &e.rows {
                result.rows += 1;
                if row.mv.legal(&pos).is_none() {
                    continue;
                }
                let child = board.play(row.mv).ok_or_else(inconsistent)?;
                if let Some(found) = lookup(&child, draw, |k| book.find(k))? {
                    found.key.board()?.set_position(&mut child_pos)?;
                    let x = best(&found, &child_pos, draw).0;
                    result.inside += 1;
                    result.matched +=
                        u64::from(matches!(i64::from(x) + i64::from(row.value), 0 | -1));
                } else {
                    result.unscored += u64::from(!row.scored);
                }
            }
        }
    }
    Ok(result)
}

/// 見積もり。読み取り量は順読み分、メモリはキャッシュと呼び出し側の入出力を除く概算。
#[derive(Debug)]
pub struct Estimate {
    /// 出力局面数。
    pub positions: u64,
    /// 出力行数。
    pub rows: u64,
    /// 解く局面数。部分伝播は上限。
    pub nodes: u64,
    /// 解く手の数。部分伝播は平均から推定。
    pub moves: u64,
    /// 必要メモリ (byte)。
    pub memory_bytes: u64,
    /// 順読みするバイト数。
    pub read_bytes: u64,
}

/// 親を一度に探す局面の数の目安。
const PARENT_BATCH: u64 = 4096;

/// 抜き取りの内部辺率を使う。標本が空なら全手を内部辺とする。
pub fn estimate<S: ReadAt>(
    book: &BookFile<S>,
    layer: &Layer,
    draw: i32,
    method: Method,
    sample: Sample,
    obs: &mut Observer<'_>,
) -> Result<Estimate> {
    validate(draw, obs)?;
    let edits = Edits::new(book, layer, draw, obs)?;
    let (n, m) = counts(book, obs)?;
    let positions = n + edits.new.len() as u64;
    let rows = m + edits.added;
    let nodes = match method {
        Method::Full => positions,
        Method::Partial { limit } => positions.min(limit as u64),
    };
    let moves = ((rows as u128 * nodes as u128).div_ceil(positions.max(1) as u128)) as u64;
    let edges = if sample.rows == 0 {
        moves
    } else {
        (moves as u128 * sample.inside.min(sample.rows) as u128).div_ceil(sample.rows as u128)
            as u64
    };
    let size = |x| usize::try_from(x).map_err(|_| Error::TooLarge("局面数または手数".into()));
    let (nodes_len, edges) = (size(nodes)?, size(edges)?);
    let solve = match method {
        Method::Full => full::estimate_bytes(nodes_len, edges, rows)?,
        Method::Partial { .. } => {
            // 親を探す候補は局面ごとに 13 KB ほどで、まとめて引く上限まで溜める。
            let probes = 3 * (13 << 10) * nodes.min(PARENT_BATCH);
            solve::estimate_peak_bytes(nodes_len, edges)? + 512 * nodes + 128 * moves + probes
        }
    };
    let passes = 1
        + u64::from(matches!(book.format(), Format::Ybb { .. }))
        + u64::from(book.rows().is_none())
        + 2 * u64::from(method == Method::Full);
    let edit_bytes = edits.entries.values().map(|e| 256 + e.rows.len() as u64 * 32).sum::<u64>();
    Ok(Estimate {
        positions,
        rows,
        nodes,
        moves,
        memory_bytes: solve + edit_bytes + (8 << 20),
        read_bytes: book.size().saturating_mul(passes),
    })
}
