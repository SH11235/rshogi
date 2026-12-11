//! 対局の設定で定跡が発動しない局面と、過去の局面へ戻っても定跡が選びうる手を数える。
//!
//! 定跡の全局面をエンジンと同じ絞り込み (`rshogi_book::check_position`) で引く。
//! 問題があれば終了コード 1 で終わる。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use rshogi_book::{Book, BookOptions, check_position, priority_book_paths};
use rshogi_core::position::Position;
use rshogi_core::types::Color;

/// 書き出しで指さない手 (bench・record) に付ける値。`BookEval*Limit` の下限と同じで、
/// 下限をこの値まで下げない限り選ばれないので、この値の手しか無い局面は設定の事故に数えない。
const UNPLAYED_VALUE: i32 = -30000;

#[derive(Parser, Debug)]
#[command(about = "対局の設定で定跡が発動しない局面・過去の局面へ戻る手を選びうる局面を数える")]
struct Cli {
    /// エンジンの BookDir と BookFile を合わせたパス。優先定跡 (`<名前>-000.db` 等) もエンジンと同じ順に読む
    #[arg(long)]
    book: PathBuf,
    /// csa_client の設定ファイル。`[engine.options]` を USI のオプションとして読む
    #[arg(long)]
    csa_config: Option<PathBuf>,
    /// USI のオプション `NAME=VALUE`。`--csa-config` より後に当てる (複数可)
    #[arg(long = "option", value_name = "NAME=VALUE")]
    options: Vec<String>,
    /// 問題ごとに出す局面の例の数
    #[arg(long, default_value_t = 5)]
    examples: usize,
}

/// 定跡に関わる設定。エンジンの起動時の既定値から始める。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Settings {
    book: BookOptions,
    ignore_book_ply: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            book: BookOptions::default(),
            ignore_book_ply: true,
        }
    }
}

impl Settings {
    fn set(&mut self, name: &str, value: &str) -> Result<()> {
        if name == "IgnoreBookPly" {
            self.ignore_book_ply = value == "true" || value == "1";
            return Ok(());
        }
        self.book.set_usi_option(name, value).map_err(anyhow::Error::msg)?;
        Ok(())
    }
}

fn csa_config_options(path: &Path) -> Result<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("{}", path.display()))?;
    let value: toml::Value =
        toml::from_str(&text).with_context(|| format!("{}", path.display()))?;
    let Some(table) = value.get("engine").and_then(|e| e.get("options")) else {
        return Ok(Vec::new());
    };
    let Some(table) = table.as_table() else {
        bail!("{}: [engine.options] is not a table", path.display());
    };
    Ok(table
        .iter()
        .map(|(name, value)| {
            let value = match value {
                toml::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (name.clone(), value)
        })
        .collect())
}

fn parse_option(arg: &str) -> Result<(String, String)> {
    let Some((name, value)) = arg.split_once('=') else {
        bail!("--option expects NAME=VALUE: {arg}");
    };
    Ok((name.trim().to_string(), value.trim().to_string()))
}

fn side_name(color: Color) -> &'static str {
    match color {
        Color::Black => "black",
        Color::White => "white",
    }
}

/// 問題ごとの件数 (手番別) と例。
#[derive(Default)]
struct Finding {
    by_side: BTreeMap<&'static str, u64>,
    examples: Vec<String>,
}

impl Finding {
    fn add(&mut self, side: Color, limit: usize, example: impl FnOnce() -> String) {
        *self.by_side.entry(side_name(side)).or_default() += 1;
        if self.examples.len() < limit {
            self.examples.push(example());
        }
    }

    fn total(&self) -> u64 {
        self.by_side.values().sum()
    }

    fn print(&self, title: &str) {
        let sides: Vec<String> = self.by_side.iter().map(|(s, n)| format!("{s} {n}")).collect();
        println!("{title}: {} ({})", self.total(), sides.join(", "));
        for example in &self.examples {
            println!("  {example}");
        }
    }
}

#[derive(Default)]
struct Report {
    positions: u64,
    fired: u64,
    no_legal_moves: u64,
    unplayed_only: u64,
    beyond_book_moves: u64,
    not_found: u64,
    unparsable: u64,
    ply_zero: Finding,
    suppressed: Finding,
    repeatable: Finding,
}

impl Report {
    fn has_problem(&self) -> bool {
        self.ply_zero.total() > 0 || self.suppressed.total() > 0 || self.repeatable.total() > 0
    }
}

fn check_text_book(
    path: &Path,
    books: &[Book],
    settings: &Settings,
    examples: usize,
    report: &mut Report,
) -> Result<()> {
    let reader = BufReader::new(File::open(path).with_context(|| format!("{}", path.display()))?);
    let options = &settings.book;
    let mut position = Position::new();
    for line in reader.lines() {
        let line = line.with_context(|| format!("{}", path.display()))?;
        let Some(sfen) = line.strip_prefix("sfen ") else {
            continue;
        };
        let sfen = sfen.trim();
        report.positions += 1;
        if position.set_sfen(sfen).is_err() {
            report.unparsable += 1;
            continue;
        }
        let side = position.side_to_move();
        let ply = position.game_ply();
        // 対局の局面の手数は 1 から数えるので、手数 0 の局面は手数を無視しないと引けない。
        if ply == 0 && !settings.ignore_book_ply {
            report.ply_zero.add(side, examples, || format!("sfen {sfen}"));
            continue;
        }
        if ply > 0 && ply > options.book_moves {
            report.beyond_book_moves += 1;
            continue;
        }
        let Some(result) = check_position(books, &position, options) else {
            report.not_found += 1;
            continue;
        };
        if result.legal_moves == 0 {
            report.no_legal_moves += 1;
            continue;
        }
        if result.suppressed() && result.best_value.is_some_and(|v| v <= UNPLAYED_VALUE) {
            report.unplayed_only += 1;
            continue;
        }
        if result.suppressed() {
            report.suppressed.add(side, examples, || format!("sfen {sfen}"));
            continue;
        }
        report.fired += 1;
        let repeatable: Vec<String> = result
            .repeatable_choices()
            .map(|c| format!("{} {}", c.move_usi, c.value))
            .collect();
        if !repeatable.is_empty() {
            report.repeatable.add(side, examples, || {
                format!(
                    "sfen {sfen} : {} (draw value {})",
                    repeatable.join(", "),
                    result.draw_value
                )
            });
        }
    }
    Ok(())
}

fn print_settings(settings: &Settings) {
    let o = &settings.book;
    let per_side = |v: Option<i32>| v.map_or("-1".to_string(), |v| v.to_string());
    println!(
        "settings: USI_OwnBook={} IgnoreBookPly={} FlippedBook={} BookMoves={} BookSelectValue={} \
         BookEvalDiff={} BookEvalBlackDiff={} BookEvalWhiteDiff={} \
         BookEvalBlackLimit={} BookEvalWhiteLimit={} \
         BookDepthLimit={} BookDepthBlackLimit={} BookDepthWhiteLimit={} \
         NarrowBook={} ConsiderBookMoveCount={} DrawValueBlack={} DrawValueWhite={}",
        o.own_book,
        settings.ignore_book_ply,
        o.flipped_book,
        o.book_moves,
        o.select_value,
        o.eval_diff,
        per_side(o.eval_black_diff),
        per_side(o.eval_white_diff),
        o.eval_black_limit,
        o.eval_white_limit,
        o.depth_limit,
        per_side(o.depth_black_limit),
        per_side(o.depth_white_limit),
        o.narrow_book,
        o.consider_move_count,
        o.draw_value_black,
        o.draw_value_white,
    );
}

fn run(cli: &Cli) -> Result<bool> {
    let mut settings = Settings::default();
    let mut options = Vec::new();
    if let Some(path) = &cli.csa_config {
        options.extend(csa_config_options(path)?);
    }
    for arg in &cli.options {
        options.push(parse_option(arg)?);
    }
    for (name, value) in &options {
        settings.set(name, value)?;
    }
    print_settings(&settings);
    if !settings.book.own_book {
        println!("USI_OwnBook=false: the engine does not use the book");
        return Ok(false);
    }

    let paths = priority_book_paths(&cli.book, |msg| eprintln!("{msg}"));
    let mut books = Vec::with_capacity(paths.len());
    for path in &paths {
        let book = Book::from_path(path, settings.ignore_book_ply)
            .with_context(|| format!("{}", path.display()))?;
        books.push(book);
    }

    let mut report = Report::default();
    for (path, book) in paths.iter().zip(&books) {
        if book.is_ybb() {
            println!("book: {} (.ybb, positions are not listed)", path.display());
            continue;
        }
        println!("book: {}", path.display());
        check_text_book(path, &books, &settings, cli.examples, &mut report)?;
    }

    println!("positions: {}", report.positions);
    println!("fired: {}", report.fired);
    println!("no legal book moves: {}", report.no_legal_moves);
    println!("only moves valued {UNPLAYED_VALUE}: {}", report.unplayed_only);
    println!("beyond BookMoves: {}", report.beyond_book_moves);
    println!("not found by the engine lookup: {}", report.not_found);
    println!("unparsable sfen: {}", report.unparsable);
    report.ply_zero.print("ply 0 with IgnoreBookPly=false (never found in a game)");
    report
        .suppressed
        .print("suppressed by the book options (book moves exist, none chosen)");
    report
        .repeatable
        .print("may repeat a previous position (chosen move value <= draw value)");
    Ok(!report.has_problem())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(&cli) {
        Ok(true) => {
            println!("result: OK");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("result: NG");
            ExitCode::from(1)
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HIRATE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 0";
    const BENCH_ONLY: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 0";

    fn write_book(dir: &Path) -> PathBuf {
        let path = dir.join("book.db");
        std::fs::write(
            &path,
            format!(
                "#YANEURAOU-DB2016 1.00\nsfen {HIRATE}\n7g7f none 100 0 2\n5g5f none -30000 0 0\nsfen {BENCH_ONLY}\n3c3d none -30000 0 0\n"
            ),
        )
        .unwrap();
        path
    }

    fn report_for(book: &Path, options: &[(&str, &str)]) -> Report {
        let mut settings = Settings::default();
        for (name, value) in options {
            settings.set(name, value).unwrap();
        }
        let books = vec![Book::from_path(book, settings.ignore_book_ply).unwrap()];
        let mut report = Report::default();
        check_text_book(book, &books, &settings, 5, &mut report).unwrap();
        report
    }

    #[test]
    fn each_accident_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let book = write_book(dir.path());
        let base = [("FlippedBook", "false"), ("BookSelectValue", "true")];
        let ok = report_for(&book, &[base[0], base[1], ("DrawValueBlack", "-70")]);
        assert!(!ok.has_problem());
        assert_eq!(ok.fired, 1);
        assert_eq!(ok.unplayed_only, 1);

        let limit = report_for(&book, &[base[0], base[1], ("BookEvalBlackLimit", "101")]);
        assert_eq!(limit.suppressed.total(), 1);
        let depth = report_for(&book, &[base[0], base[1], ("BookDepthLimit", "1")]);
        assert_eq!(depth.suppressed.total(), 1);
        let draw = report_for(&book, &[base[0], base[1], ("DrawValueBlack", "100")]);
        assert_eq!(draw.repeatable.total(), 1);
        assert!(draw.repeatable.examples[0].ends_with(": 7g7f 100 (draw value 100)"));
        let ply = report_for(&book, &[base[0], base[1], ("IgnoreBookPly", "false")]);
        assert_eq!(ply.ply_zero.total(), 2);
    }

    #[test]
    fn csa_config_options_are_read_as_usi_strings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("csa.toml");
        std::fs::write(
            &path,
            "[engine]\npath = \"x\"\n[engine.options]\nBookEvalBlackLimit = 100\nFlippedBook = false\nBookFile = \"book.db\"\n",
        )
        .unwrap();
        let mut options = csa_config_options(&path).unwrap();
        options.sort();
        assert_eq!(
            options,
            [
                ("BookEvalBlackLimit".to_string(), "100".to_string()),
                ("BookFile".to_string(), "book.db".to_string()),
                ("FlippedBook".to_string(), "false".to_string()),
            ]
        );
        let mut settings = Settings::default();
        for (name, value) in &options {
            settings.set(name, value).unwrap();
        }
        assert_eq!(settings.book.eval_black_limit, 100);
        assert!(!settings.book.flipped_book);
        assert!(settings.set("BookEvalWhiteLimit", "x").is_err());
    }
}
