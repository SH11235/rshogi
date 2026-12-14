//! 対局の設定で定跡が発動しない局面と、過去の局面へ戻っても定跡が選びうる手を数える。
//!
//! 定跡の全局面をエンジンと同じ絞り込み (`rshogi_book::check_position`) で引く。
//! 問題があれば終了コード 1 で終わる。

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Parser;
use rshogi_book::{
    Book, BookOptions, BookPositionCheck, BookValueTieBreak, check_position, priority_book_paths,
};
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
    /// 引く順の定跡のうち、`book_mine master export` で書き出した定跡 (複数可)。
    /// これ以外は値のある定跡として扱い、発動しない局面と千日手の項を情報の行にだけ出す。
    /// 付け忘れで事故を見逃さないよう、これか `--no-own-book` のどちらかを必ず指定する
    #[arg(
        long = "own-book",
        value_name = "PATH",
        required_unless_present = "no_own_book"
    )]
    own_books: Vec<PathBuf>,
    /// 書き出しの定跡を使わず、値のある定跡だけを検査する
    #[arg(long, conflicts_with = "own_books")]
    no_own_book: bool,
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

    /// エンジンが定跡を引くときのキー (`IgnoreBookPly` なら末尾の手数を落とす)。
    fn lookup_key<'a>(&self, sfen: &'a str) -> &'a str {
        match sfen.rsplit_once(' ') {
            Some((head, ply))
                if self.ignore_book_ply
                    && !ply.is_empty()
                    && ply.bytes().all(|b| b.is_ascii_digit()) =>
            {
                head
            }
            _ => sfen,
        }
    }
}

/// csa_client がエンジンへ送るのと同じ文字列にする。
fn toml_option_value(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::Integer(n) => Some(n.to_string()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Float(f) => Some(f.to_string()),
        _ => None,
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
        .filter_map(|(name, value)| toml_option_value(value).map(|v| (name.clone(), v)))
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

/// 項目ごとの件数 (手番別) と例。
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
    flipped_used: u64,
    fired: u64,
    no_legal_moves: u64,
    unplayed_only: u64,
    beyond_book_moves: u64,
    not_found: u64,
    unparsable: u64,
    ply_zero_used: u64,
    ply_zero: Finding,
    suppressed: Finding,
    repeatable: Finding,
    suppressed_valued: Finding,
    repeatable_valued: Finding,
}

impl Report {
    fn has_problem(&self) -> bool {
        self.ply_zero.total() > 0 || self.suppressed.total() > 0 || self.repeatable.total() > 0
    }
}

/// 定跡の局面を列挙して検査する。同じ局面 (エンジンの引くキーが同じ) は 1 回だけ数える。
struct Checker<'a> {
    books: &'a [Book],
    own: &'a [bool],
    settings: &'a Settings,
    examples: usize,
    seen: HashSet<u64>,
    report: Report,
}

fn key_hash(key: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

impl Checker<'_> {
    fn check_text_book(&mut self, path: &Path) -> Result<()> {
        let reader =
            BufReader::new(File::open(path).with_context(|| format!("{}", path.display()))?);
        let mut position = Position::new();
        for line in reader.lines() {
            let line = line.with_context(|| format!("{}", path.display()))?;
            let Some(sfen) = line.strip_prefix("sfen ") else {
                continue;
            };
            if position.set_sfen(sfen.trim()).is_err() {
                self.report.unparsable += 1;
                continue;
            }
            let sfen = position.to_sfen();
            if self.seen.insert(key_hash(self.settings.lookup_key(&sfen))) {
                self.report.positions += 1;
                self.check(&position, &sfen, None);
            }
            if self.settings.book.flipped_book {
                self.check_flipped(&sfen);
            }
        }
        Ok(())
    }

    /// 反転した局面を、エンジンが反転して引くときだけ数える (直接のキーで引ける局面はそちらで数える)。
    fn check_flipped(&mut self, sfen: &str) {
        let Some(flipped) = rshogi_book::flipped_key(sfen) else {
            return;
        };
        let hash = key_hash(self.settings.lookup_key(&flipped));
        if self.seen.contains(&hash) {
            return;
        }
        let mut position = Position::new();
        if position.set_sfen(&flipped).is_err() {
            return;
        }
        if let Some(result) = check_position(self.books, &position, &self.settings.book)
            && result.flipped
        {
            self.seen.insert(hash);
            self.report.flipped_used += 1;
            self.check(&position, &flipped, Some(result));
        }
    }

    fn check(&mut self, position: &Position, sfen: &str, flipped_hit: Option<BookPositionCheck>) {
        let flipped = flipped_hit.is_some();
        let examples = self.examples;
        let label = || {
            if flipped {
                format!("sfen {sfen} (flipped lookup)")
            } else {
                format!("sfen {sfen}")
            }
        };
        let report = &mut self.report;
        let options = &self.settings.book;
        let side = position.side_to_move();
        let ply = position.game_ply();
        // 対局の局面の手数は 1 から数えるので、手数 0 の局面は手数を無視しないと引けない。
        if ply == 0 {
            if !self.settings.ignore_book_ply {
                report.ply_zero.add(side, examples, label);
                return;
            }
            if !flipped {
                report.ply_zero_used += 1;
            }
        }
        if ply > options.book_moves {
            report.beyond_book_moves += 1;
            return;
        }
        let Some(result) = flipped_hit.or_else(|| check_position(self.books, position, options))
        else {
            report.not_found += 1;
            return;
        };
        if result.legal_moves == 0 {
            report.no_legal_moves += 1;
            return;
        }
        let own = self.own[result.book_index];
        if result.suppressed() {
            if result.best_value.is_some_and(|v| v <= UNPLAYED_VALUE) {
                report.unplayed_only += 1;
            } else if own {
                report.suppressed.add(side, examples, label);
            } else {
                report.suppressed_valued.add(side, examples, label);
            }
            return;
        }
        report.fired += 1;
        let repeatable: Vec<String> = result
            .repeatable_choices()
            .map(|c| format!("{} {}", c.move_usi, c.value))
            .collect();
        if repeatable.is_empty() {
            return;
        }
        let example = || {
            format!("{} : {} (draw value {})", label(), repeatable.join(", "), result.draw_value)
        };
        if own {
            report.repeatable.add(side, examples, example);
        } else {
            report.repeatable_valued.add(side, examples, example);
        }
    }
}

fn print_settings(settings: &Settings) {
    let o = &settings.book;
    let per_side = |v: Option<i32>| v.map_or("-1".to_string(), |v| v.to_string());
    let tie_break = match o.value_tie_break {
        BookValueTieBreak::Count => "count",
        BookValueTieBreak::Depth => "depth",
        BookValueTieBreak::Random => "random",
    };
    println!(
        "settings: USI_OwnBook={} IgnoreBookPly={} FlippedBook={} BookMoves={} BookSelectValue={} \
         BookValueTieBreak={tie_break} BookEvalDiff={} BookEvalBlackDiff={} BookEvalWhiteDiff={} \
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

/// 引く順の定跡ごとに、`--own-book` で指定した書き出しかを返す。
fn own_flags(paths: &[PathBuf], own_books: &[PathBuf]) -> Result<Vec<bool>> {
    let canonical =
        |path: &Path| path.canonicalize().with_context(|| format!("{}", path.display()));
    let chain: Vec<PathBuf> = paths.iter().map(|p| canonical(p)).collect::<Result<_>>()?;
    let mut own = vec![false; paths.len()];
    for path in own_books {
        let target = canonical(path)?;
        let Some(index) = chain.iter().position(|p| *p == target) else {
            bail!("--own-book {} is not one of the books the engine reads", path.display());
        };
        own[index] = true;
    }
    Ok(own)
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

    // 手数を無視した定跡は ply=0 でも、実戦は初手から ply >= 1。
    if settings.book.book_moves < 1 {
        println!(
            "BookMoves={}: the engine does not use the book from move 1",
            settings.book.book_moves
        );
        return Ok(false);
    }

    let paths = priority_book_paths(&cli.book, |msg| eprintln!("{msg}"));
    let own = own_flags(&paths, &cli.own_books)?;
    let mut books = Vec::with_capacity(paths.len());
    for path in &paths {
        let book = Book::from_path(path, settings.ignore_book_ply)
            .with_context(|| format!("{}", path.display()))?;
        books.push(book);
    }
    let mut checker = Checker {
        books: &books,
        own: &own,
        settings: &settings,
        examples: cli.examples,
        seen: HashSet::new(),
        report: Report::default(),
    };
    for ((path, book), own) in paths.iter().zip(&books).zip(&own) {
        let role = if *own { "own" } else { "valued" };
        if book.is_ybb() {
            println!("book: {} ({role}, .ybb, positions are not listed)", path.display());
            continue;
        }
        println!("book: {} ({role})", path.display());
        checker.check_text_book(path)?;
    }
    let report = checker.report;

    println!("positions: {}", report.positions);
    println!("flipped lookups: {}", report.flipped_used);
    println!("fired: {}", report.fired);
    println!("no legal book moves: {}", report.no_legal_moves);
    println!("only moves valued {UNPLAYED_VALUE}: {}", report.unplayed_only);
    println!("beyond BookMoves: {}", report.beyond_book_moves);
    println!("not found by the engine lookup: {}", report.not_found);
    println!("unparsable sfen: {}", report.unparsable);
    if report.ply_zero_used > 0 {
        println!(
            "note: {} positions are written with ply 0; BookMoves={} still limits the game ply, \
             so the book is not used after move {}",
            report.ply_zero_used, settings.book.book_moves, settings.book.book_moves
        );
    }
    report.ply_zero.print("ply 0 with IgnoreBookPly=false (never found in a game)");
    report
        .suppressed
        .print("own book suppressed by the book options (book moves exist, none chosen)");
    report
        .repeatable
        .print("own book may repeat a previous position (chosen move value <= draw value)");
    report
        .suppressed_valued
        .print("info: valued book suppressed by the book options");
    report
        .repeatable_valued
        .print("info: valued book move chosen even when it repeats (value <= draw value)");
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

    /// 書き出しと同じ形 (main は値 100・depth 0、bench は −30000)。
    fn exported_text() -> String {
        format!(
            "#YANEURAOU-DB2016 1.00\nsfen {HIRATE}\n7g7f none 100 0 2\n5g5f none -30000 0 0\nsfen {BENCH_ONLY}\n3c3d none -30000 0 0\n"
        )
    }

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    fn run_check(book: &Path, own_books: &[PathBuf], options: &[(&str, &str)]) -> Report {
        let mut settings = Settings::default();
        for (name, value) in
            [("FlippedBook", "false"), ("BookSelectValue", "true")].iter().chain(options)
        {
            settings.set(name, value).unwrap();
        }
        let paths = priority_book_paths(book, |_| {});
        let own = own_flags(&paths, own_books).unwrap();
        let books: Vec<Book> = paths
            .iter()
            .map(|p| Book::from_path(p, settings.ignore_book_ply).unwrap())
            .collect();
        let mut checker = Checker {
            books: &books,
            own: &own,
            settings: &settings,
            examples: 5,
            seen: HashSet::new(),
            report: Report::default(),
        };
        for path in &paths {
            checker.check_text_book(path).unwrap();
        }
        checker.report
    }

    #[test]
    fn zero_book_moves_disables_even_ply_zero_exports() {
        let dir = tempfile::tempdir().unwrap();
        let book = write(dir.path(), "book.db", &exported_text());
        let mut cli = Cli::try_parse_from([
            "book_option_check",
            "--book",
            book.to_str().unwrap(),
            "--own-book",
            book.to_str().unwrap(),
            "--option",
            "FlippedBook=false",
            "--option",
            "DrawValueBlack=-50",
            "--option",
            "BookMoves=0",
        ])
        .unwrap();
        assert!(!run(&cli).unwrap());
        cli.options.push("BookMoves=1".into());
        assert!(run(&cli).unwrap());
    }

    #[test]
    fn each_accident_in_own_book_is_a_problem() {
        let dir = tempfile::tempdir().unwrap();
        let book = write(dir.path(), "book.db", &exported_text());
        let own = std::slice::from_ref(&book);
        let ok = run_check(&book, own, &[("DrawValueBlack", "-50")]);
        assert!(!ok.has_problem());
        assert_eq!((ok.positions, ok.fired, ok.unplayed_only), (2, 1, 1));
        assert_eq!(ok.ply_zero_used, 2);

        let limit = run_check(&book, own, &[("BookEvalBlackLimit", "101")]);
        assert_eq!(limit.suppressed.total(), 1);
        let depth = run_check(&book, own, &[("BookDepthLimit", "1")]);
        assert_eq!(depth.suppressed.total(), 1);
        let draw = run_check(&book, own, &[("DrawValueBlack", "100")]);
        assert_eq!(draw.repeatable.total(), 1);
        assert!(draw.repeatable.examples[0].ends_with(": 7g7f 100 (draw value 100)"));
        let ply = run_check(&book, own, &[("IgnoreBookPly", "false")]);
        assert_eq!(ply.ply_zero.total(), 2);
        assert!(ply.has_problem());
    }

    #[test]
    fn valued_book_findings_are_information_only() {
        let dir = tempfile::tempdir().unwrap();
        let book = write(dir.path(), "book.db", &exported_text());
        let report =
            run_check(&book, &[], &[("DrawValueBlack", "100"), ("BookEvalWhiteLimit", "101")]);
        assert!(!report.has_problem());
        assert_eq!(report.repeatable_valued.total(), 1);
        assert_eq!(report.repeatable.total(), 0);
        let report = run_check(&book, &[], &[("BookEvalBlackLimit", "101")]);
        assert!(!report.has_problem());
        assert_eq!(report.suppressed_valued.total(), 1);
    }

    #[test]
    fn priority_book_decides_the_role_and_positions_are_counted_once() {
        let dir = tempfile::tempdir().unwrap();
        let own = write(dir.path(), "book-000.db", &exported_text());
        let valued = write(
            dir.path(),
            "book.db",
            &format!("#YANEURAOU-DB2016 1.00\nsfen {HIRATE}\n2g2f none 300 20 1\n"),
        );
        let report = run_check(&valued, std::slice::from_ref(&own), &[("DrawValueBlack", "100")]);
        assert_eq!(report.positions, 2);
        assert_eq!(report.repeatable.total(), 1);
        assert_eq!(report.repeatable_valued.total(), 0);
        assert!(run_check(&valued, &[], &[]).repeatable.total() == 0);
        assert!(own_flags(std::slice::from_ref(&valued), std::slice::from_ref(&own)).is_err());
    }

    #[test]
    fn flipped_lookups_are_checked_with_the_game_side() {
        let dir = tempfile::tempdir().unwrap();
        let book = write(
            dir.path(),
            "book.db",
            &format!("#YANEURAOU-DB2016 1.00\nsfen {HIRATE}\n7g7f none 100 0 2\n"),
        );
        let own = std::slice::from_ref(&book);
        let options = [("FlippedBook", "true"), ("BookEvalWhiteLimit", "101")];
        let report = run_check(&book, own, &options);
        assert_eq!((report.positions, report.flipped_used, report.fired), (1, 1, 1));
        assert_eq!(report.suppressed.total(), 1);
        assert!(report.suppressed.examples[0].ends_with("(flipped lookup)"));
        assert_eq!(report.ply_zero_used, 1);
        assert_eq!(run_check(&book, own, &[]).flipped_used, 0);
    }

    #[test]
    fn own_book_or_no_own_book_is_required() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(["book_option_check", "--book", "b.db"].iter().chain(args))
        };
        assert!(parse(&[]).is_err());
        assert!(parse(&["--own-book", "b.db", "--no-own-book"]).is_err());
        assert!(parse(&["--own-book", "b.db"]).unwrap().own_books.len() == 1);
        assert!(parse(&["--no-own-book"]).unwrap().no_own_book);
    }

    #[test]
    fn csa_config_options_are_read_as_csa_client_sends_them() {
        let dir = tempfile::tempdir().unwrap();
        let path = write(
            dir.path(),
            "csa.toml",
            "[engine]\npath = \"x\"\n[engine.options]\nBookEvalBlackLimit = 50\nBookMoves = 200.0\nFlippedBook = false\nBookFile = \"book.db\"\n",
        );
        let mut options = csa_config_options(&path).unwrap();
        options.sort();
        assert_eq!(
            options,
            [
                ("BookEvalBlackLimit".to_string(), "50".to_string()),
                ("BookFile".to_string(), "book.db".to_string()),
                ("BookMoves".to_string(), "200".to_string()),
                ("FlippedBook".to_string(), "false".to_string()),
            ]
        );
        let mut settings = Settings::default();
        for (name, value) in &options {
            settings.set(name, value).unwrap();
        }
        assert_eq!((settings.book.eval_black_limit, settings.book.book_moves), (50, 200));
        assert!(!settings.book.flipped_book);
        assert!(settings.set("BookEvalWhiteLimit", "x").is_err());
    }
}
