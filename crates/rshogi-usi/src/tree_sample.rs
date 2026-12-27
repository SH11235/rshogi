//! 探索木の局面の書き出し（`search-tree-sample` feature）の USI 側。
//!
//! `TreeSamplePpm` が 0 超で `TreeSampleOut` が空でないときだけ、`go` ごとに探索木の局面を採取し、
//! 探索の終わりに PSV（40 byte、評価値は静的評価値、指し手・勝敗なし、padding bit 1 が探索木標本）で書き出す。

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rshogi_core::search::{Search, TreeSample};

/// 1 回の探索で積む標本の上限。超えた分は捨てる（探索の後半の局面から落ちる）。
pub(crate) const TREE_SAMPLE_CAPACITY: usize = 524_288;

/// PSV の padding の bit 1。探索木の標本を示す。
const PSV_PADDING_TREE_SAMPLE: u8 = 1 << 1;
const PSV_SIZE: usize = 40;
/// 1 ファイルの長さの目安。書き込みの後にこの長さ以上なら閉じ、次の探索から新しいファイルに書く。
/// 長く動くプロセスの標本を、閉じたファイルから順に転送して消せるようにする。
const ROTATE_BYTES: u64 = 256 * 1024 * 1024;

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
    /// 書き出し先。`TreeSampleOut` を変えるたびに作り直す。
    sink: Option<Arc<Mutex<TreeSampleSink>>>,
}

impl TreeSampleSettings {
    pub(crate) fn probability(&self) -> f64 {
        f64::from(self.ppm) / 1_000_000.0
    }

    /// `TreeSampleOut` を設定する。空なら書き出さない。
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

/// PSV ファイルへの書き込みと切り詰め。書き込み失敗の復旧を試験で再現するために分けてある。
trait SinkFile {
    /// `pos` から `bytes` を書いて OS へ渡す。
    fn write_at(&mut self, pos: u64, bytes: &[u8]) -> io::Result<()>;
    /// ファイルを `len` byte に切り詰める。
    fn truncate(&mut self, len: u64) -> io::Result<()>;
}

impl SinkFile for File {
    fn write_at(&mut self, pos: u64, bytes: &[u8]) -> io::Result<()> {
        self.seek(SeekFrom::Start(pos))?;
        self.write_all(bytes)?;
        self.flush()
    }

    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.set_len(len)
    }
}

/// 書き込みの失敗。
#[derive(Debug)]
enum WriteError {
    /// 書き込みに失敗したが、最後に成功した位置まで戻した。
    Restored(io::Error),
    /// 書き込みに失敗し、戻すことにも失敗した。ファイルの末尾が 40 byte の境界からずれている
    /// おそれがあるので、以後は書かない。
    Unrestored {
        write: io::Error,
        restore: io::Error,
    },
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restored(err) => {
                write!(f, "{err} (the file was restored to its last good length)")
            }
            Self::Unrestored { write, restore } => write!(
                f,
                "{write}; restoring the file to its last good length also failed ({restore}), \
                 so no further samples are written and the end of the file must be checked"
            ),
        }
    }
}

/// `len` から `bytes` を書く。成功したら `len` を進め、失敗したら `len` まで切り詰める。
fn write_restoring(
    file: &mut impl SinkFile,
    len: &mut u64,
    bytes: &[u8],
) -> Result<(), WriteError> {
    match file.write_at(*len, bytes) {
        Ok(()) => {
            *len += bytes.len() as u64;
            Ok(())
        }
        Err(write) => match file.truncate(*len) {
            Ok(()) => Err(WriteError::Restored(write)),
            Err(restore) => Err(WriteError::Unrestored { write, restore }),
        },
    }
}

/// PSV ファイルへの書き出し。`ROTATE_BYTES` に達するたびに新しいファイルへ切り替える。
///
/// 名前に pid とファイルを作った時刻を入れ、`create_new` で作る。複数の機械が同じ共有フォルダへ書いても、
/// pid が再利用されても、別のファイルの途中へ追記しない。書き込みに失敗したら、最後に成功した
/// 位置まで切り詰めて 40 byte の境界を保つ。戻せないときは、以後書かない。
#[derive(Debug)]
pub(crate) struct TreeSampleSink {
    dir: PathBuf,
    file: Option<File>,
    /// 開いたファイルのパス。警告に出す。
    path: Option<PathBuf>,
    /// 成功した書き込みの終わりの位置。
    len: u64,
    /// 切り詰めに失敗して、境界を保てなくなった。
    broken: bool,
    /// この長さ以上になったらファイルを閉じる。
    rotate_bytes: u64,
}

impl TreeSampleSink {
    fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            file: None,
            path: None,
            len: 0,
            broken: false,
            rotate_bytes: ROTATE_BYTES,
        }
    }

    fn open(&self) -> io::Result<(File, PathBuf)> {
        std::fs::create_dir_all(&self.dir)?;
        let mut stamp = unique_stamp();
        loop {
            let path =
                self.dir.join(format!("tree-sample-{}-{stamp:016x}.psv", std::process::id()));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => return Ok((file, path)),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    stamp = stamp.wrapping_add(1)
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn append(&mut self, samples: &[TreeSample]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        if self.broken {
            return Err(self.describe("an earlier write failed and the file could not be restored"));
        }
        let mut bytes = Vec::with_capacity(samples.len() * PSV_SIZE);
        for sample in samples {
            let mut record = [0u8; PSV_SIZE];
            record[..32].copy_from_slice(&sample.to_packed_sfen());
            record[32..34].copy_from_slice(&sample.psv_score().to_le_bytes());
            let game_ply = sample.game_ply.clamp(0, i32::from(u16::MAX)) as u16;
            record[36..38].copy_from_slice(&game_ply.to_le_bytes());
            record[39] = PSV_PADDING_TREE_SAMPLE;
            bytes.extend_from_slice(&record);
        }
        if self.file.is_none() {
            let (file, path) = self
                .open()
                .map_err(|err| format!("cannot create a file in {}: {err}", self.dir.display()))?;
            self.file = Some(file);
            self.path = Some(path);
            self.len = 0;
        }
        let file = self.file.as_mut().expect("opened above");
        match write_restoring(file, &mut self.len, &bytes) {
            Ok(()) => {
                if self.len >= self.rotate_bytes {
                    self.file = None;
                }
                Ok(())
            }
            Err(err) => {
                if matches!(err, WriteError::Unrestored { .. }) {
                    self.broken = true;
                }
                Err(self.describe(&err.to_string()))
            }
        }
    }

    fn describe(&self, message: &str) -> String {
        match &self.path {
            Some(path) => format!("{}: {message}", path.display()),
            None => message.to_string(),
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
    use rshogi_core::types::{Color, Square, Value};

    #[test]
    fn consecutive_searches_do_not_share_shifted_random_streams() {
        let golden = 0x9e37_79b9_7f4a_7c15u64;
        let first = mix_seed(1, 0);
        let second = mix_seed(1, 1);
        assert_ne!(second, first.wrapping_add(golden));
        assert_ne!(first, second);
    }

    fn startpos_sample() -> TreeSample {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("sfen");
        TreeSample {
            board: std::array::from_fn(|i| pos.piece_on(Square::from_u8(i as u8).expect("square"))),
            hands: [pos.hand(Color::Black), pos.hand(Color::White)],
            side_to_move: pos.side_to_move(),
            king_squares: [pos.king_square(Color::Black), pos.king_square(Color::White)],
            game_ply: pos.game_ply(),
            static_eval: Value::new(-300),
        }
    }

    /// 先頭から `fail_after` byte だけ書いて失敗する、メモリ上のファイル。
    struct FlakyFile {
        data: Vec<u8>,
        fail_after: Option<usize>,
        truncate_fails: bool,
    }

    impl SinkFile for FlakyFile {
        fn write_at(&mut self, pos: u64, bytes: &[u8]) -> io::Result<()> {
            self.data.truncate(pos as usize);
            if let Some(limit) = self.fail_after.take() {
                self.data.extend_from_slice(&bytes[..limit.min(bytes.len())]);
                return Err(io::Error::other("injected write failure"));
            }
            self.data.extend_from_slice(bytes);
            Ok(())
        }

        fn truncate(&mut self, len: u64) -> io::Result<()> {
            if self.truncate_fails {
                return Err(io::Error::other("injected truncate failure"));
            }
            self.data.truncate(len as usize);
            Ok(())
        }
    }

    #[test]
    fn a_failed_write_is_rolled_back_and_later_writes_keep_earlier_records() {
        let mut file = FlakyFile {
            data: Vec::new(),
            fail_after: None,
            truncate_fails: false,
        };
        let mut len = 0;
        write_restoring(&mut file, &mut len, &[1; PSV_SIZE]).expect("first write");
        file.fail_after = Some(PSV_SIZE + 7);
        let err = write_restoring(&mut file, &mut len, &[2; 3 * PSV_SIZE]).expect_err("fails");
        assert!(matches!(err, WriteError::Restored(_)));
        assert_eq!(file.data.len(), PSV_SIZE, "失敗した書き込みは残らない");
        assert_eq!(len, PSV_SIZE as u64);
        write_restoring(&mut file, &mut len, &[3; PSV_SIZE]).expect("write after the failure");
        assert_eq!(file.data.len(), 2 * PSV_SIZE);
        assert_eq!(&file.data[..PSV_SIZE], &[1; PSV_SIZE]);
        assert_eq!(&file.data[PSV_SIZE..], &[3; PSV_SIZE]);
    }

    #[test]
    fn sink_stops_writing_after_an_unrestorable_failure() {
        let dir = std::env::temp_dir().join(format!("rshogi_tree_sink_{}", std::process::id()));
        let mut sink = TreeSampleSink::new(dir.clone());
        sink.broken = true;
        assert!(sink.append(&[startpos_sample()]).is_err());
        assert!(!dir.exists(), "壊れた後はファイルも作らない");
    }

    #[test]
    fn sink_starts_a_new_file_once_the_limit_is_reached() {
        let dir = std::env::temp_dir().join(format!("rshogi_tree_rotate_{}", std::process::id()));
        let mut sink = TreeSampleSink::new(dir.clone());
        sink.rotate_bytes = 2 * PSV_SIZE as u64;
        for count in [1, 1, 3, 1] {
            sink.append(&vec![startpos_sample(); count]).expect("append");
        }
        let mut sizes: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .map(|entry| entry.expect("entry").metadata().expect("metadata").len())
            .collect();
        sizes.sort_unstable();
        drop(sink);
        std::fs::remove_dir_all(&dir).expect("remove dir");
        let size = PSV_SIZE as u64;
        assert_eq!(sizes, [size, 2 * size, 3 * size], "1 探索の標本は 2 つのファイルに分けない");
    }
}
