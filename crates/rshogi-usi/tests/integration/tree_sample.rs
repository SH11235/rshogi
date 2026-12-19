//! 探索木の局面の書き出し（`search-tree-sample` feature）の USI 統合テスト。
//!
//! - `TreeSamplePpm` が 0 のままなら書き出さず、`info string tree_sample` も出さないこと
//! - 書き出した PSV が 40 byte の倍数で、評価値・指し手・勝敗が 0、padding が探索木標本であること
//! - 書き出しの有無で、同じ node 数の探索の最後の段の結果（値・node 数・読み筋）と最善手が変わらないこと
//!   （探索が消費した node 数そのものの一致は rshogi-core 側のテストが確かめる）
//! - 同じフォルダへ書く別プロセスのファイルが衝突しないこと

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// 一時フォルダを Drop で消す。テストが panic しても残さない。
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "rshogi_tree_sample_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Material 評価で `go nodes 100000` を 1 回走らせ、`bestmove` までの stdout を返す。
fn run_search(extra_options: &str) -> String {
    let mut child = Command::new(assert_cmd::cargo::cargo_bin!("rshogi-usi"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn engine");
    let stdout = child.stdout.take().expect("stdout");
    let (sender, receiver) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut output = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.expect("read line");
            output.push_str(&line);
            output.push('\n');
            if line.starts_with("bestmove ") {
                let _ = sender.send(());
            }
        }
        output
    });
    let stdin = child.stdin.as_mut().expect("stdin");
    write!(
        stdin,
        "usi\nsetoption name MaterialLevel value 9\n{extra_options}isready\n\
         position startpos\ngo nodes 100000\n"
    )
    .expect("write commands");
    receiver.recv_timeout(Duration::from_secs(30)).expect("bestmove");
    writeln!(stdin, "quit").expect("write quit");
    child.wait().expect("wait engine");
    reader.join().expect("join reader")
}

fn sample_options(dir: &Path, ppm: &str) -> String {
    format!(
        "setoption name TreeSamplePpm value {ppm}\n\
         setoption name TreeSampleOutDir value {}\n",
        dir.display()
    )
}

/// 最後の `info depth` 行から、時間と NPS を除いた探索の結果を取り出す。
fn final_search_result(stdout: &str) -> Vec<&str> {
    let line = stdout.lines().rfind(|l| l.starts_with("info depth ")).expect("info depth line");
    let mut tokens = line.split_whitespace().peekable();
    let mut kept = Vec::new();
    while let Some(token) = tokens.next() {
        if token == "time" || token == "nps" || token == "hashfull" {
            tokens.next();
            continue;
        }
        kept.push(token);
    }
    kept
}

fn bestmove(stdout: &str) -> &str {
    stdout.lines().find(|l| l.starts_with("bestmove ")).expect("bestmove line")
}

fn only_psv(dir: &Path) -> Vec<u8> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| entry.expect("dir entry").path())
        .collect();
    assert_eq!(files.len(), 1, "プロセスごとに 1 ファイル: {files:?}");
    std::fs::read(files.pop().expect("one file")).expect("read psv")
}

#[test]
fn tree_sample_off_by_default_writes_nothing() {
    let dir = TempDir::new("off");
    let stdout =
        run_search(&format!("setoption name TreeSampleOutDir value {}\n", dir.0.display()));
    assert!(!stdout.contains("tree_sample"), "{stdout}");
    assert_eq!(std::fs::read_dir(&dir.0).expect("read dir").count(), 0);
}

#[test]
fn tree_sample_writes_psv_records() {
    let dir = TempDir::new("on");
    let stdout = run_search(&sample_options(&dir.0, "10000"));
    let bytes = only_psv(&dir.0);
    assert!(!bytes.is_empty(), "標本が 1 局面も書かれていない:\n{stdout}");
    assert_eq!(bytes.len() % 40, 0);
    for record in bytes.as_chunks::<40>().0 {
        assert_eq!(&record[32..36], &[0, 0, 0, 0], "score と move16 は 0");
        let game_ply = u16::from_le_bytes([record[36], record[37]]);
        assert!(game_ply >= 1, "探索の root の手数以上");
        assert_eq!(record[38], 0, "game_result は 0");
        assert_eq!(record[39], 1 << 1, "padding は探索木標本");
    }
    let summary = stdout.lines().find(|l| l.contains("tree_sample written=")).expect("summary");
    let records = bytes.len() / 40;
    assert!(summary.contains(&format!("written={records} ")), "{summary}");
    assert!(summary.contains(&format!("accepted={records} ")), "{summary}");
    assert!(summary.contains("dropped_full=0"), "{summary}");
}

#[test]
fn tree_sample_does_not_change_the_search() {
    // 既定の構成と、定跡を読むときの構成（MultiPV 3・EvalHash なし）の両方で確かめる。
    for base in [
        "",
        "setoption name MultiPV value 3\nsetoption name UseEvalHash value false\n",
    ] {
        let dir = TempDir::new("same");
        let without = run_search(base);
        let with = run_search(&format!("{base}{}", sample_options(&dir.0, "50000")));
        assert_eq!(final_search_result(&without), final_search_result(&with), "{base:?}");
        assert_eq!(bestmove(&without), bestmove(&with), "{base:?}");
        assert!(with.contains("tree_sample written="), "採取が動いていない: {with}");
        assert!(!only_psv(&dir.0).is_empty(), "標本が 1 局面も書かれていない: {base:?}");
    }
}

#[test]
fn tree_sample_processes_write_separate_files() {
    let dir = TempDir::new("two");
    run_search(&sample_options(&dir.0, "50000"));
    run_search(&sample_options(&dir.0, "50000"));
    let files: Vec<_> = std::fs::read_dir(&dir.0).expect("read dir").collect();
    assert_eq!(files.len(), 2, "プロセスごとに別のファイル");
    for entry in files {
        let bytes = std::fs::read(entry.expect("entry").path()).expect("read psv");
        assert!(!bytes.is_empty() && bytes.len() % 40 == 0);
    }
}
