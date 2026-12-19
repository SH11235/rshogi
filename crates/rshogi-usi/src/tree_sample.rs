//! 探索木の局面の書き出し（`search-tree-sample` feature）の USI 側。
//!
//! `TreeSamplePpm` が 0 超で `TreeSampleOutDir` が空でないときだけ、`go` ごとに探索木の局面を採取し、
//! 探索の終わりに PSV（40 byte、評価値・指し手・勝敗なし、padding bit 1 が探索木標本）で書き出す。

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rshogi_core::search::{Search, TreeSample};

/// 1 回の探索で積む標本の上限。超えた分は捨てる（探索の後半の局面から落ちる）。
pub(crate) const TREE_SAMPLE_CAPACITY: usize = 65_536;

/// PSV の padding の bit 1。探索木の標本を示す。
const PSV_PADDING_TREE_SAMPLE: u8 = 1 << 1;
const PSV_SIZE: usize = 40;

/// 書き出しの設定。
#[derive(Debug, Default)]
pub(crate) struct TreeSampleSettings {
    /// 静的評価 1 回あたりの採択確率（100 万分率）。0 は採取しない。
    pub(crate) ppm: u32,
    /// 乱数の種。0 ならプロセスごとに時刻と pid から決める。
    pub(crate) seed: u64,
    /// これまでに採取を設定して始めた `go` の数。
    searches: u64,
    /// 0 のときの種。最初に使うときに決める。
    process_seed: Option<u64>,
    /// 書き出し先。`TreeSampleOutDir` を変えるたびに作り直す。
    sink: Option<Arc<Mutex<TreeSampleSink>>>,
}

impl TreeSampleSettings {
    pub(crate) fn probability(&self) -> f64 {
        f64::from(self.ppm) / 1_000_000.0
    }

    /// `TreeSampleOutDir` を設定する。空なら書き出さない。
    pub(crate) fn set_out_dir(&mut self, dir: Option<PathBuf>) {
        self.sink = dir.map(|dir| Arc::new(Mutex::new(TreeSampleSink::new(dir))));
    }

    /// 次の `go` で採取する書き出し先と探索ごとの種。採取しない設定なら `None`。
    pub(crate) fn next_search(&mut self) -> Option<(Arc<Mutex<TreeSampleSink>>, u64)> {
        if self.ppm == 0 {
            return None;
        }
        let sink = Arc::clone(self.sink.as_ref()?);
        let base = if self.seed != 0 {
            self.seed
        } else {
            *self
                .process_seed
                .get_or_insert_with(|| mix_seed(unique_stamp(), u64::from(std::process::id())))
        };
        let seed = mix_seed(base, self.searches);
        self.searches += 1;
        Some((sink, seed))
    }
}

/// 探索ごとの種。探索側の乱数が `seed` から同じ幅ずつ進むので、`base + index * 定数` のままだと
/// 隣の探索の列が 1 つずれただけになる。混ぜてから渡す。
pub(crate) fn mix_seed(base: u64, index: u64) -> u64 {
    let mut value = base.wrapping_add(index.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// 起動ごとに違う値（時刻のナノ秒）。
fn unique_stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// プロセスごとに 1 つ作る PSV ファイル。
///
/// 名前に pid と起動時刻を入れ、`create_new` で作る。複数の機械が同じ共有フォルダへ書いても、
/// pid が再利用されても、別のファイルの途中へ追記しない。書き込みに失敗したら、最後に成功した
/// 位置まで切り詰めて 40 byte の境界を保つ。戻せないときは、以後書かない。
#[derive(Debug)]
pub(crate) struct TreeSampleSink {
    dir: PathBuf,
    file: Option<File>,
    /// 成功した書き込みの終わりの位置。
    len: u64,
    /// 切り詰めに失敗して、境界を保てなくなった。
    broken: bool,
}

impl TreeSampleSink {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: None,
            len: 0,
            broken: false,
        }
    }

    fn open(&self) -> io::Result<File> {
        std::fs::create_dir_all(&self.dir)?;
        let mut stamp = unique_stamp();
        loop {
            let path =
                self.dir.join(format!("tree-sample-{}-{stamp:016x}.psv", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok(file),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    stamp = stamp.wrapping_add(1)
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn append(&mut self, samples: &[TreeSample]) -> io::Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.broken {
            return Err(io::Error::other(
                "an earlier write failed and the file could not be restored",
            ));
        }
        let mut bytes = Vec::with_capacity(samples.len() * PSV_SIZE);
        for sample in samples {
            let mut record = [0u8; PSV_SIZE];
            record[..32].copy_from_slice(&sample.to_packed_sfen());
            let game_ply = sample.game_ply.clamp(0, i32::from(u16::MAX)) as u16;
            record[36..38].copy_from_slice(&game_ply.to_le_bytes());
            record[39] = PSV_PADDING_TREE_SAMPLE;
            bytes.extend_from_slice(&record);
        }
        if self.file.is_none() {
            self.file = Some(self.open()?);
        }
        let file = self.file.as_mut().expect("opened above");
        let result = file
            .seek(SeekFrom::Start(self.len))
            .and_then(|_| file.write_all(&bytes))
            .and_then(|_| file.flush());
        match result {
            Ok(()) => {
                self.len += bytes.len() as u64;
                Ok(())
            }
            Err(err) => {
                if file.set_len(self.len).is_err() {
                    self.broken = true;
                }
                Err(err)
            }
        }
    }
}

/// 探索 1 回ぶんの標本を `sink` へ書き、採取の内訳を `info string` に出す。
/// 止められた探索の標本も有効な局面なので書く。
pub(crate) fn flush_tree_samples(search: &mut Search, sink: &Mutex<TreeSampleSink>) {
    let mut samples = Vec::new();
    search.drain_tree_samples(&mut samples);
    let stats = search.tree_sample_stats();
    let written = match sink.lock().unwrap_or_else(|e| e.into_inner()).append(&samples) {
        Ok(()) => samples.len(),
        Err(err) => {
            println!("info string Warning: tree sample write failed: {err}");
            0
        }
    };
    println!(
        "info string tree_sample written={written} drawn={} accepted={} dropped_full={} \
         rejected_in_check={} rejected_capture={} rejected_promotion={} rejected_no_quiet={}",
        stats.drawn,
        stats.accepted,
        stats.dropped_full,
        stats.rejected_in_check,
        stats.rejected_capture,
        stats.rejected_promotion,
        stats.rejected_no_quiet,
    );
    io::stdout().flush().ok();
}

#[cfg(test)]
mod tests {
    use super::*;
    use rshogi_core::position::Position;
    use rshogi_core::types::{Color, Square};

    #[test]
    fn consecutive_searches_do_not_share_shifted_random_streams() {
        let golden = 0x9e37_79b9_7f4a_7c15u64;
        let first = mix_seed(1, 0);
        let second = mix_seed(1, 1);
        assert_ne!(second, first.wrapping_add(golden));
        assert_ne!(first, second);
    }

    #[test]
    fn same_seed_and_index_reproduce_the_same_stream() {
        assert_eq!(mix_seed(7, 3), mix_seed(7, 3));
        assert_ne!(mix_seed(7, 3), mix_seed(8, 3));
    }

    #[test]
    fn sink_restores_a_40_byte_boundary_after_a_failed_write() {
        let dir = std::env::temp_dir().join(format!("rshogi_tree_sink_{}", std::process::id()));
        let mut sink = TreeSampleSink::new(dir.clone());
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("sfen");
        let sample = TreeSample {
            board: std::array::from_fn(|i| pos.piece_on(Square::from_u8(i as u8).expect("square"))),
            hands: [pos.hand(Color::Black), pos.hand(Color::White)],
            side_to_move: pos.side_to_move(),
            king_squares: [pos.king_square(Color::Black), pos.king_square(Color::White)],
            game_ply: pos.game_ply(),
        };
        sink.append(&[sample]).expect("first write");
        assert_eq!(sink.len, PSV_SIZE as u64);
        // 後ろに余分なバイトが残った状態を作り、次の書き込みが成功した位置から始まることを確かめる。
        sink.file.as_mut().expect("file").write_all(&[0xff; 7]).expect("garbage");
        sink.append(&[sample]).expect("second write");
        let path = std::fs::read_dir(&dir)
            .expect("dir")
            .next()
            .expect("entry")
            .expect("entry")
            .path();
        let bytes = std::fs::read(&path).expect("read");
        assert_eq!(bytes.len(), 2 * PSV_SIZE);
        std::fs::remove_dir_all(&dir).ok();
    }
}
