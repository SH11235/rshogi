//! 定跡を合流して評価値を伝え直す。
use anyhow::{Result, anyhow, bail, ensure};
use clap::{Parser, ValueEnum};
use rshogi_book_file::{
    book::BookFile,
    error::Error,
    layer::{Layer, read_db},
    merge::{Method, Outcome, estimate, merge, partial_limit, sample},
    source::FileSource,
};
use std::{
    fs,
    io::{BufWriter, Write},
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use tempfile::NamedTempFile;

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq)]
enum Mode {
    Auto,
    Partial,
    Full,
}

#[derive(Parser)]
#[command(about = "定跡に手を足し、千日手を考慮して評価値を伝え直す")]
struct Args {
    /// 元の定跡 (.db または .ybb)
    #[arg(long)]
    base: PathBuf,
    /// 足す定跡 (.db)。複数指定可
    #[arg(long)]
    add: Vec<PathBuf>,
    /// 出力先 (元と同じ形式)
    #[arg(long, required_unless_present = "dry_run")]
    out: Option<PathBuf>,
    /// 千日手の評価値。部分伝播では、元の定跡を伝播したときと同じ値にする
    #[arg(long, default_value_t = 0, allow_negative_numbers = true)]
    draw_value: i32,
    /// 解き直す範囲の選び方
    #[arg(long, value_enum, default_value_t = Mode::Auto)]
    method: Mode,
    /// 部分伝播で解き直す局面数の上限。auto は超えると全体を解き、省くと定跡の大きさから決める
    #[arg(long)]
    partial_limit: Option<usize>,
    /// 見積もりと伝播済みかの抜き取りだけを行う
    #[arg(long)]
    dry_run: bool,
}

fn main() -> Result<()> {
    // すぐ終わらせると、書きかけの一時ファイルが残る。
    ctrlc::set_handler(|| INTERRUPTED.store(true, Ordering::Relaxed))?;
    run(Args::parse())
}

fn name(method: Method) -> &'static str {
    match method {
        Method::Full => "full",
        Method::Partial { .. } => "partial",
    }
}

/// 書き出し先。シンボリックリンクなら、リンクが指すファイル。
fn output_path(out: &Path) -> Result<PathBuf> {
    if out.exists() {
        return Ok(fs::canonicalize(out)?);
    }
    ensure!(!out.is_symlink(), "出力先のリンクが指すファイルがありません");
    let name = out.file_name().ok_or_else(|| anyhow!("出力先がファイルではありません"))?;
    let dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok(fs::canonicalize(dir)?.join(name))
}

/// `target` と同じディレクトリの一時ファイル。できあがるファイルの権限は、既にあればそれに、無ければ umask に従う。
fn temporary(target: &Path) -> Result<NamedTempFile> {
    let dir = target.parent().ok_or_else(|| anyhow!("出力先がファイルではありません"))?;
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let tmp = builder.tempfile_in(dir)?;
    if let Ok(existing) = fs::metadata(target) {
        ensure!(existing.is_file(), "出力先がファイルではありません");
        tmp.as_file().set_permissions(existing.permissions())?;
    }
    Ok(tmp)
}

fn run(args: Args) -> Result<()> {
    let start = Instant::now();
    let mut obs = |_| {
        if INTERRUPTED.load(Ordering::Relaxed) {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    };
    let mut book = BookFile::open(FileSource::open(&args.base)?)?;
    book.build_index(&mut obs)?;
    let mut layer = Layer::new();
    for path in &args.add {
        for e in read_db(&FileSource::open(path)?)? {
            layer.add(&book, &e.key, e.ply, &e.rows)?
        }
    }
    let draw = args.draw_value;
    let check = sample(&book, draw, 256, &mut obs)?;
    let partial = Method::Partial {
        limit: args.partial_limit.unwrap_or(match args.method {
            Mode::Partial => usize::MAX,
            _ => partial_limit(&book),
        }),
    };
    let mut method = match args.method {
        Mode::Auto if !layer.is_empty() && check.inside > 0 && check.matched == check.inside => {
            partial
        }
        Mode::Partial => partial,
        _ => Method::Full,
    };
    eprintln!(
        "sample matched={} inside={} ratio={}",
        check.matched,
        check.inside,
        check.ratio().map_or_else(|| "unknown".to_string(), |x| x.to_string())
    );
    if method == partial && check.matched != check.inside {
        eprintln!("警告: 伝播値が合わない手があります。全体の伝播を推奨します");
    }
    if method == partial {
        eprintln!("元の定跡を、千日手の評価値 {draw} で伝播済みとみなします");
    }
    if args.dry_run {
        for candidate in [Method::Full, partial] {
            let est = estimate(&book, &layer, draw, candidate, check, &mut obs)?;
            eprintln!(
                "estimate method={} positions={} rows={} nodes={} moves={} memory_bytes={} read_bytes={}",
                name(candidate),
                est.positions,
                est.rows,
                est.nodes,
                est.moves,
                est.memory_bytes,
                est.read_bytes
            );
        }
        eprintln!("dry-run method={} elapsed={:.3}s", name(method), start.elapsed().as_secs_f64());
        return Ok(());
    }
    let out = args.out.as_deref().ok_or_else(|| anyhow!("--out が必要です"))?;
    let target = output_path(out)?;
    for path in std::iter::once(&args.base).chain(&args.add) {
        ensure!(fs::canonicalize(path)? != target, "入力とは別の出力先を指定してください");
    }
    let (tmp, summary) = loop {
        let mut tmp = temporary(&target)?;
        let mut writer = BufWriter::new(&mut tmp);
        match merge(&book, &layer, draw, method, &mut writer, &mut obs) {
            Ok(Outcome::Done(summary)) => {
                writer.flush()?;
                drop(writer);
                break (tmp, summary);
            }
            Ok(Outcome::TooWide) | Err(Error::NotPropagated(_)) if args.method == Mode::Auto => {
                eprintln!("部分伝播では解けないため、全体を解きます");
                method = Method::Full;
            }
            Ok(Outcome::TooWide) => bail!("部分伝播の局面数が上限を超えました"),
            Err(e) => return Err(e.into()),
        }
    };
    ensure!(!INTERRUPTED.load(Ordering::Relaxed), Error::Cancelled);
    tmp.persist(&target)?;
    eprintln!(
        "method={} positions={} rows={} solved={} added_positions={} added_rows={} changed_values={} changed_moves={} elapsed={:.3}s",
        name(method),
        summary.positions,
        summary.rows,
        summary.solved,
        summary.added_positions,
        summary.added_rows,
        summary.changed_values,
        summary.changed_moves,
        start.elapsed().as_secs_f64()
    );
    if summary.unscored > 0 {
        eprintln!("評価値の書かれていない手が {} あり、0 として計算しました", summary.unscored);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dry_run_and_atomic_output() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.db");
        let add = dir.path().join("add.db");
        let out = dir.path().join("out.db");
        let input = "#YANEURAOU-DB2016 1.00\nsfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i4i none 8 5 1\n";
        fs::write(&base, input).unwrap();
        fs::write(&add, "sfen 4k4/9/9/9/9/9/9/9/5K3 w - 2\n5a4a none 42 7 1\n").unwrap();
        let args = || {
            Args::parse_from([
                "book_merge",
                "--base",
                base.to_str().unwrap(),
                "--add",
                add.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
                "--draw-value",
                "-7",
            ])
        };
        let mut dry = args();
        dry.dry_run = true;
        run(dry).unwrap();
        assert!(!out.exists());
        run(args()).unwrap();
        let expected = fs::read_to_string(&out).unwrap();
        assert!(expected.contains("5i4i none -42 5 1"));
        let mut limited = args();
        limited.method = Mode::Partial;
        limited.partial_limit = Some(0);
        assert!(run(limited).is_err());
        assert_eq!(fs::read_to_string(&out).unwrap(), expected);
        let mut same = args();
        same.out = Some(base.clone());
        assert!(run(same).is_err());
        assert_eq!(fs::read_to_string(base).unwrap(), input);
    }

    /// 元の定跡が両方の向きで載せている局面には、足す `.db` が分かれていても、向きごとに重ねる。
    #[test]
    fn both_sides_of_a_position_are_merged_separately() {
        let sides = |black, white| {
            let board = "sfen 4k4/9/9/9/9/9/9/9/4K4";
            [
                format!("{board} b - 1\n5i4i none {black} 5 1\n"),
                format!("{board} w - 1\n5a6a none {white} 5 1\n"),
            ]
        };
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: String| {
            let path = dir.path().join(name);
            fs::write(&path, text).unwrap();
            path
        };
        let base = write("base.db", sides(30, 10).concat());
        let [black, white] = sides(80, 110);
        let together = write("together.db", format!("{white}{black}"));
        let apart = [write("black.db", black), write("white.db", white)];
        let out = dir.path().join("out.db");
        for method in [Mode::Auto, Mode::Partial, Mode::Full] {
            for add in [vec![together.clone()], apart.to_vec()] {
                run(Args {
                    base: base.clone(),
                    add,
                    out: Some(out.clone()),
                    draw_value: 0,
                    method,
                    partial_limit: None,
                    dry_run: false,
                })
                .unwrap();
                assert_eq!(fs::read_to_string(&out).unwrap(), sides(80, 110).concat());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn output_follows_links_and_keeps_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.db");
        let input = "#YANEURAOU-DB2016 1.00\nsfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i4i none 8 5 1\n";
        fs::write(&base, input).unwrap();
        let run_to = |out: &Path| {
            run(Args::parse_from([
                "book_merge",
                "--base",
                base.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
            ]))
        };
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;

        let fresh = dir.path().join("fresh.db");
        run_to(&fresh).unwrap();
        assert_eq!(mode(&fresh), mode(&base));

        let old = dir.path().join("old.db");
        fs::write(&old, "").unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o640)).unwrap();
        let link = dir.path().join("link.db");
        symlink(&old, &link).unwrap();
        run_to(&link).unwrap();
        assert_eq!((fs::read_to_string(&old).unwrap().as_str(), mode(&old)), (input, 0o640));
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());

        let same = dir.path().join("same.db");
        symlink(&base, &same).unwrap();
        assert!(run_to(&same).is_err());
        assert_eq!(fs::read_to_string(&base).unwrap(), input);

        fs::remove_file(&old).unwrap();
        assert!(run_to(&link).is_err());
        assert!(link.is_symlink());
    }
}
