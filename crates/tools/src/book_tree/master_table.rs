//! 定跡の元データの列、行、読み書きと検査。

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use std::borrow::Borrow;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader};
use std::path::Path;

pub(super) const COLUMNS: [&str; 13] = [
    "key",
    "ply",
    "move",
    "role",
    "source",
    "evals",
    "nodes",
    "cond",
    "value_kind",
    "lineage",
    "tier",
    "since",
    "note",
];
pub(super) const ROLES: [&str; 4] = ["main", "alt", "bench", "record"];

pub(super) fn is_unplayed(role: &str) -> bool {
    matches!(role, "bench" | "record")
}
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row(Vec<String>);
impl Row {
    pub(super) fn from_fields(fields: &[(&str, String)]) -> Self {
        let mut row = Self(vec![String::new(); COLUMNS.len()]);
        for (name, value) in fields {
            row.set(name, value.clone());
        }
        row
    }
    pub(super) fn parse_line(line: &str, at: usize) -> Result<Self> {
        let row = Self::split_line(line);
        ensure!(row.0.len() == COLUMNS.len(), "元データの {at} 行目の列の数が違います");
        Ok(row)
    }
    // 事前検査済みの表から一部の列だけ再読する経路では、列数や role を再検査しない。
    pub(super) fn split_line(line: &str) -> Self {
        Self(line.split('\t').map(str::to_owned).collect())
    }
    pub(super) fn first_eval(&self) -> Result<Option<i32>> {
        self.get("evals")
            .split(',')
            .next()
            .filter(|v| !v.is_empty())
            .map(str::parse)
            .transpose()
            .map_err(Into::into)
    }
    pub(super) fn tsv(&self) -> String {
        self.0.join("\t")
    }
    pub(super) fn get_optional(&self, column: &str) -> Option<&str> {
        self.0.get(index(column)).map(String::as_str)
    }
    pub(super) fn get(&self, column: &str) -> &str {
        &self.0[index(column)]
    }
    pub(super) fn set(&mut self, column: &str, value: String) {
        self.0[index(column)] = value;
    }
}
fn index(column: &str) -> usize {
    COLUMNS.iter().position(|c| *c == column).expect("既知の列")
}

pub(super) fn check_header(header: &str) -> Result<()> {
    const OLD: &str = "key\tply\tmove\trole\tsource\tevals\tnodes\tlineage\ttier\tsince\tnote";
    ensure!(header != OLD, "元データは古い書式 (11 列) です。13 列への移行が必要です");
    ensure!(header == COLUMNS.join("\t"), "元データの見出しが違います");
    Ok(())
}

pub(super) fn condition_name(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

pub(super) fn lineage_kind(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b))
}

/// 手数 (その局面で次に指す手の番号) が 1 以上の 10 進の数字で、局面の手番と偶奇が合わなければ理由を返す。
/// 空の手数は検査しない。桁数に上限を置かないので、偶奇は最後の桁で決める。
pub(super) fn ply_side_mismatch(key: &str, ply: &str) -> Option<String> {
    if ply.is_empty() {
        return None;
    }
    if !ply.bytes().all(|b| b.is_ascii_digit()) || ply.bytes().all(|b| b == b'0') {
        return Some(format!("手数は空か 1 以上の 10 進の数字にしてください: {ply:?}"));
    }
    let black = match key.split(' ').nth(1) {
        Some("b") => true,
        Some("w") => false,
        _ => return None,
    };
    let odd = (ply.as_bytes()[ply.len() - 1] - b'0') % 2 == 1;
    (odd != black).then(|| {
        format!(
            "{}の局面なのに {ply} 手目です (1 以上で、先手番は奇数、後手番は偶数)",
            if black { "先手番" } else { "後手番" }
        )
    })
}

pub(super) fn validate_metadata(row: &Row) -> Result<()> {
    let evals = row.get("evals");
    let cond = row.get("cond");
    let kind = row.get("value_kind");
    if evals.is_empty() {
        ensure!(
            cond.is_empty() && kind.is_empty(),
            "evals が空なら cond・value_kind も空にしてください"
        );
    } else {
        ensure!(condition_name(cond), "cond は空でない条件名・unknown・mixed にしてください");
        let n = evals.split(',').count();
        let valid = match kind {
            "unknown" => true,
            "single" => n == 1,
            _ => kind.split_once(':').is_some_and(|(prefix, count)| {
                !count.is_empty()
                    && count.bytes().all(|b| b.is_ascii_digit())
                    && match prefix {
                        "mean" => n >= 2 && count.trim_start_matches('0') == n.to_string(),
                        "tree" => count.bytes().any(|b| b != b'0') && n == 1,
                        _ => false,
                    }
            }),
        };
        ensure!(valid, "value_kind が不正、または evals の個数と合いません");
    }
    if !row.get("lineage").is_empty() {
        for entry in row.get("lineage").split(',') {
            ensure!(
                entry.split_once(':').is_some_and(|(kind, name)| {
                    lineage_kind(kind) && !name.is_empty() && !name.chars().any(char::is_whitespace)
                }),
                "lineage は <種類>:<名前> のカンマ区切りにしてください"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn test_row(fields: &[(&str, String)]) -> Row {
    let mut row = Row::from_fields(fields);
    if !row.get("evals").is_empty() {
        for name in ["cond", "value_kind"] {
            if !fields.iter().any(|(f, _)| *f == name) {
                row.set(name, "unknown".into());
            }
        }
    }
    row
}

#[cfg(test)]
pub(super) fn test_line(fields: &[(&str, String)]) -> String {
    test_row(fields).0.join("\t")
}

/// 局面の main・alt の手。bench・record は指さないので持たない。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct BookMove {
    pub mv: String,
    /// 読みの値の平均を丸めた値 (手番の側から)。読みが無ければ `None`。
    pub eval: Option<i32>,
}

/// 元データの局面。`moves[0]` が main。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct MasterPosition {
    pub ply: String,
    pub source: String,
    pub moves: Vec<BookMove>,
}

pub(super) fn parse_master(text: &str) -> Result<Vec<Row>> {
    read_rows(text.as_bytes())?.map(|row| row.map(|(_, row)| row)).collect()
}

pub(super) fn read_rows(
    reader: impl BufRead,
) -> Result<impl Iterator<Item = Result<(usize, Row)>>> {
    let mut lines = reader.lines();
    let header = lines.next().transpose()?;
    check_header(header.as_deref().unwrap_or(""))?;
    Ok(ParsedRows {
        lines: lines.enumerate(),
        buffer: std::collections::VecDeque::new(),
    })
}

fn parse_row(at: usize, line: std::io::Result<String>) -> Result<(usize, Row)> {
    let row = Row::parse_line(&line?, at)?;
    ensure!(ROLES.contains(&row.get("role")), "元データの {at} 行目の role が不正です");
    validate_metadata(&row).with_context(|| format!("元データの {at} 行目"))?;
    Ok((at, row))
}

/// 行を塊ごとに並べて解釈し、元の行の順に返す。エラーも行の順に返るので、最初のエラーは 1 行ずつ解釈したときと同じ。
struct ParsedRows<L> {
    lines: L,
    buffer: std::collections::VecDeque<Result<(usize, Row)>>,
}

impl<L: Iterator<Item = (usize, std::io::Result<String>)>> Iterator for ParsedRows<L> {
    type Item = Result<(usize, Row)>;

    fn next(&mut self) -> Option<Self::Item> {
        // 一度に持つ行を塊の分 (数十 MB) に抑える。
        const CHUNK: usize = 1 << 16;
        if self.buffer.is_empty() {
            // 読み込みのエラーは呼び出し側がそこで止まるので、その行までで塊を切る (先読みを続けない)。
            let mut chunk: Vec<(usize, std::io::Result<String>)> = Vec::new();
            for (i, line) in self.lines.by_ref() {
                let failed = line.is_err();
                chunk.push((i, line));
                if failed || chunk.len() == CHUNK {
                    break;
                }
            }
            self.buffer = chunk
                .into_par_iter()
                .map(|(i, line)| parse_row(i + 2, line))
                .collect::<Vec<_>>()
                .into();
        }
        self.buffer.pop_front()
    }
}

pub(super) fn format_master(rows: &[Row]) -> String {
    let mut text = COLUMNS.join("\t");
    text.push('\n');
    for row in rows {
        text.push_str(&row.tsv());
        text.push('\n');
    }
    text
}

/// 局面ごとに main・alt の手を main を先頭に集め、bench・record は数だけ返す。
pub(super) fn read_master(path: &Path) -> Result<(BTreeMap<String, MasterPosition>, usize)> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} を読めません", path.display()))?;
    parse_master_rows(BufReader::new(file))
}

pub(super) fn parse_master_rows(
    reader: impl BufRead,
) -> Result<(BTreeMap<String, MasterPosition>, usize)> {
    positions_from_rows(read_rows(reader)?)
}

pub(super) fn positions_from_rows<R: Borrow<Row>>(
    rows: impl IntoIterator<Item = Result<(usize, R)>>,
) -> Result<(BTreeMap<String, MasterPosition>, usize)> {
    let mut positions: BTreeMap<String, MasterPosition> = BTreeMap::new();
    let mut records = 0;
    let mut mains = BTreeSet::new();
    for row in rows {
        let (at, row) = row?;
        let row = row.borrow();
        let role = row.get("role");
        if is_unplayed(role) {
            records += 1;
            continue;
        }
        let eval = mean_eval(row.get("evals"))
            .with_context(|| format!("元データの {at} 行目の evals が不正です"))?;
        // 同じ局面の行が続くので、局面が既にあれば key を複製しない。
        if !positions.contains_key(row.get("key")) {
            positions.insert(
                row.get("key").to_owned(),
                MasterPosition {
                    ply: String::new(),
                    source: String::new(),
                    moves: Vec::new(),
                },
            );
        }
        let position = positions.get_mut(row.get("key")).context("内部エラー: 局面がありません")?;
        ensure!(
            position.moves.iter().all(|m| m.mv != row.get("move")),
            "元データの {at} 行目の手が同じ局面で重なっています"
        );
        let book_move = BookMove {
            mv: row.get("move").to_owned(),
            eval,
        };
        if role == "main" {
            ensure!(
                mains.insert(row.get("key").to_owned()),
                "元データの {at} 行目: 局面に main が 2 つあります"
            );
            position.ply = row.get("ply").to_owned();
            position.source = row.get("source").to_owned();
            position.moves.insert(0, book_move);
        } else {
            position.moves.push(book_move);
        }
    }
    if let Some((key, _)) = positions.iter().find(|(key, _)| !mains.contains(*key)) {
        bail!("main の無い局面があります: {key}");
    }
    Ok((positions, records))
}

/// カンマ区切りの読みの値の平均を、0.5 は偶数の側へ丸める (偶数丸め)。空なら `None`。
pub(super) fn mean_eval(text: &str) -> Result<Option<i32>> {
    if text.is_empty() {
        return Ok(None);
    }
    let values: Vec<i64> = text.split(',').map(str::parse).collect::<Result<_, _>>()?;
    let sum = values.iter().try_fold(0_i64, |sum, value| {
        sum.checked_add(*value).context("evals の合計が i64 の範囲を超えています")
    })?;
    let mean = sum as f64 / values.len() as f64;
    Ok(Some(i32::try_from(mean.round_ties_even() as i64)?))
}

/// 局面ごとに main がちょうど 1 つ (丁寧な定跡の行だけでも 1 つ) で、同じ手の行が重ならないこと。
pub(super) fn validate(rows: &[Row]) -> Result<()> {
    let mut seen = BTreeSet::new();
    let mut groups: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in rows {
        validate_metadata(row)?;
        ensure!(
            seen.insert((row.get("key"), row.get("move"))),
            "同じ手の行が重なっています: {} {}",
            row.get("key"),
            row.get("move")
        );
        groups.entry(row.get("key")).or_default().push(row);
    }
    for (key, entries) in groups {
        let curated: Vec<_> =
            entries.iter().copied().filter(|r| r.get("tier") == "curated").collect();
        for subset in [entries, curated] {
            if subset.iter().any(|r| !is_unplayed(r.get("role"))) {
                ensure!(
                    subset.iter().filter(|r| r.get("role") == "main").count() == 1,
                    "{key}: main がちょうど 1 つではありません"
                );
            }
        }
    }
    Ok(())
}

/// 読みのノード数を元データの書き方 (1e9・2.3e8) にする。
pub(super) fn format_nodes(nodes: u64) -> String {
    if nodes == 0 {
        return "0".into();
    }
    let text = format!("{:.2e}", nodes as f64);
    let (mantissa, exponent) = text.split_once('e').unwrap_or((&text, "0"));
    let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
    format!("{mantissa}e{exponent}")
}

#[derive(clap::Args, Debug)]
pub(super) struct ValidateArgs {
    /// 定跡の元データの表 (TSV)
    #[arg(long)]
    master: std::path::PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<std::path::PathBuf>,
}

pub(super) fn run_validate(args: ValidateArgs) -> Result<()> {
    let file = std::fs::File::open(&args.master)
        .with_context(|| format!("{} を読めません", args.master.display()))?;
    let schema = super::schema::Schema::load(args.schema.as_deref())?;
    let mut report = validate_table(BufReader::new(file))?;
    if args.schema.is_some() {
        report.errors.extend(schema.vocabulary_errors(std::fs::read(&args.master)?)?);
        report.errors.sort_by_key(|(at, _)| *at);
    }
    write_validation_report(&report, std::io::stdout().lock())
}

fn write_validation_report(
    report: &ValidationReport,
    mut stdout: impl std::io::Write,
) -> Result<()> {
    for (_, error) in &report.errors {
        eprintln!("{error}");
    }
    ensure!(
        report.errors.is_empty(),
        "元データに {} 件の誤りがあります",
        report.errors.len()
    );
    write!(stdout, "{}", report.summary)?;
    Ok(())
}

#[derive(Default, Debug)]
pub(super) struct ValidationReport {
    pub(super) errors: Vec<(usize, String)>,
    summary: String,
}

#[derive(Default)]
struct PositionRows {
    moves: BTreeMap<String, Vec<usize>>,
    /// main・alt の行の番号。
    played: BTreeSet<usize>,
    first: usize,
    playable: [usize; 2],
    mains: [usize; 2],
}

fn without_line_ending(line: &str) -> &str {
    match line.strip_suffix('\n') {
        Some(line) => line.strip_suffix('\r').unwrap_or(line),
        None => line,
    }
}

fn validation_pool() -> Option<rayon::ThreadPool> {
    let threads = std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|value| value.parse::<std::num::NonZeroUsize>().ok())
        .map_or_else(
            || std::thread::available_parallelism().map_or(1, |cpus| cpus.get().min(16)),
            std::num::NonZeroUsize::get,
        );
    if threads == 1 {
        return None;
    }
    match rayon::ThreadPoolBuilder::new().num_threads(threads).build() {
        Ok(pool) => Some(pool),
        Err(error) => {
            eprintln!("master の検査用スレッドプールを作れないため逐次で検査します: {error}");
            None
        }
    }
}

pub(super) fn validate_table(reader: impl BufRead) -> Result<ValidationReport> {
    validate_table_with_pool(reader, None)
}

pub(super) fn validate_table_with_pool(
    mut reader: impl BufRead,
    pool: Option<&rayon::ThreadPool>,
) -> Result<ValidationReport> {
    use std::fmt::Write as _;

    let mut report = ValidationReport::default();
    let mut errors = Vec::new();
    let mut line = Vec::new();
    reader.read_until(b'\n', &mut line)?;
    match std::str::from_utf8(&line) {
        Err(_) => errors.push((1, "元データの 1 行目: UTF-8 ではありません".into())),
        Ok(line) if without_line_ending(line) != COLUMNS.join("\t") => {
            errors.push((
                1,
                format!(
                    "元データの 1 行目: {}",
                    check_header(without_line_ending(line)).unwrap_err()
                ),
            ));
        }
        Ok(_) => {}
    }
    let mut groups: BTreeMap<String, PositionRows> = BTreeMap::new();
    let mut tiers: BTreeMap<String, (BTreeSet<String>, usize)> = ["curated", "wide"]
        .into_iter()
        .map(|tier| (tier.to_owned(), (BTreeSet::new(), 0)))
        .collect();
    let mut roles: BTreeMap<String, usize> =
        ROLES.into_iter().map(|role| (role.to_owned(), 0)).collect();
    let mut sources: BTreeMap<String, usize> = BTreeMap::new();
    let mut count = 0;
    let mut at = 1;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        at += 1;
        let text = match std::str::from_utf8(&line) {
            Ok(text) => text,
            Err(_) => {
                errors.push((at, format!("元データの {at} 行目: UTF-8 ではありません")));
                continue;
            }
        };
        let row = match Row::parse_line(without_line_ending(text), at) {
            Ok(row) => row,
            Err(error) => {
                errors.push((at, error.to_string()));
                continue;
            }
        };
        count += 1;
        let mut error =
            |message: &str| errors.push((at, format!("元データの {at} 行目: {message}")));
        if row.0.iter().any(|cell| cell.contains('\r')) {
            error("セルに CR は使えません");
        }
        if row.get("since").trim().is_empty() {
            error("since が空です");
        }
        let role = row.get("role");
        if !ROLES.contains(&role) {
            error("role が不正です (main/alt/bench/record)");
        }
        let tier = row.get("tier");
        if !tiers.contains_key(tier) {
            error("tier が不正です (curated/wide)");
        }
        if !row.get("ply").bytes().all(|b| b.is_ascii_digit()) {
            error("ply は空か 10 進の数字だけにしてください");
        }
        let evals = row.get("evals");
        if mean_eval(evals).is_err() {
            error("evals は整数をカンマで区切り、合計は i64、平均は i32 の範囲にしてください");
        }
        if let Err(reason) = validate_metadata(&row) {
            error(&reason.to_string());
        }
        let key = row.get("key");
        let group = groups.entry(key.to_owned()).or_insert_with(|| PositionRows {
            first: at,
            ..Default::default()
        });
        let occurrences = group.moves.entry(row.get("move").to_owned()).or_default();
        if let Some(first) = occurrences.first() {
            error(&format!("同じ局面と手が {first} 行目と重なっています"));
        }
        occurrences.push(at);
        if matches!(role, "main" | "alt") {
            group.played.insert(at);
        }
        for scope in 0..2 {
            if scope == 1 && tier != "curated" {
                continue;
            }
            group.playable[scope] += usize::from(matches!(role, "main" | "alt"));
            group.mains[scope] += usize::from(role == "main");
        }
        if let Some((positions, moves)) = tiers.get_mut(tier) {
            positions.insert(key.to_owned());
            *moves += 1;
        }
        *roles.entry(role.to_owned()).or_default() += 1;
        *sources.entry(row.get("source").to_owned()).or_default() += 1;
    }
    if at == 1 {
        errors.push((1, "元データの 1 行目: 手の行がありません".into()));
    }
    let owned_pool = if pool.is_none() && groups.len() > 1 {
        validation_pool()
    } else {
        None
    };
    if let Some(pool) = pool.or(owned_pool.as_ref()).filter(|pool| pool.current_num_threads() > 1) {
        let mut groups_iter = groups.iter();
        loop {
            let batch: Vec<_> = groups_iter.by_ref().take(4096).collect();
            if batch.is_empty() {
                break;
            }
            let group_errors: Vec<_> = pool.install(|| {
                batch
                    .into_par_iter()
                    .flat_map_iter(|(key, group)| validate_position_rows(key, group))
                    .collect()
            });
            errors.extend(group_errors);
        }
    } else {
        errors.extend(groups.iter().flat_map(|(key, group)| validate_position_rows(key, group)));
    }
    errors.sort_by_key(|(at, _)| *at);
    report.errors = errors;
    if report.errors.is_empty() {
        writeln!(report.summary, "positions={}, moves={count}", groups.len())?;
        for (tier, (positions, moves)) in tiers {
            writeln!(report.summary, "tier {tier}: positions={}, moves={moves}", positions.len())?;
        }
        for (role, count) in roles {
            writeln!(report.summary, "role {role}: {count}")?;
        }
        for (source, count) in sources {
            writeln!(report.summary, "source {source}: {count}")?;
        }
    }
    Ok(report)
}

fn validate_position_rows(key: &str, group: &PositionRows) -> Vec<(usize, String)> {
    use crate::book_db::{position_from_sfen, strip_ply};
    use rshogi_core::movegen::{MoveList, generate_legal_all};
    use rshogi_core::types::Move;

    let mut errors = Vec::new();
    for (scope, name) in ["all", "curated"].iter().enumerate() {
        if group.playable[scope] > 0 && group.mains[scope] != 1 {
            errors.push((
                group.first,
                format!(
                    "元データの {} 行目: {key}: {name}: main がちょうど 1 つではありません",
                    group.first
                ),
            ));
        }
    }
    let mut error = |message: &str| {
        errors.push((group.first, format!("元データの {} 行目: {key}: {message}", group.first)))
    };
    let parts: Vec<_> = key.split_whitespace().collect();
    if parts.len() != 3 || parts[0].matches('K').count() != 1 || parts[0].matches('k').count() != 1
    {
        error("key は両玉を 1 枚ずつ含む SFEN の 3 フィールドにしてください");
        return errors;
    }
    let pos = match position_from_sfen(&format!("{key} 1")) {
        Ok(pos) => pos,
        Err(reason) => {
            error(&format!("key が不正です: {reason}"));
            return errors;
        }
    };
    if strip_ply(&pos.to_sfen()) != key {
        error("key が正規形ではありません");
    }
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    for (mv, lines) in &group.moves {
        // 符号が同じでも綴りの違う USI (小文字の駒・余分な文字) は合法手と見なさない。
        let decoded = Move::from_usi_strict(mv).filter(|m| {
            m.to_usi() == *mv && legal.iter().any(|legal_move| legal_move.to_u16() == m.to_u16())
        });
        let Some(decoded) = decoded else {
            for at in lines {
                errors.push((
                    *at,
                    format!("元データの {at} 行目: 合法手ではありません: {mv} ({key})"),
                ));
            }
            continue;
        };
        if super::unpromotion::is_needless_unpromotion(&pos, decoded, &legal) {
            for at in lines.iter().filter(|at| group.played.contains(at)) {
                errors.push((
                    *at,
                    format!(
                        "元データの {at} 行目: 成れる角・飛・歩の不成は main・alt にできません (master audit --apply で record にする): {mv} ({key})"
                    ),
                ));
            }
        }
    }
    errors
}

#[cfg(test)]
mod tests {
    use super::super::reply_graph::HIRATE_KEY;
    use super::*;

    #[test]
    fn validation_keeps_diagnostics_in_line_order_across_threads() {
        let mut other = row("2g2f", "alt", "curated");
        other.set("key", "invalid".into());
        let mut illegal = row("7a7b", "alt", "curated");
        illegal.set("since", String::new());
        let text = format_master(&[other, illegal, row("2g2f", "alt", "wide")]);
        let validate = |threads| {
            let pool = super::super::reply_graph::thread_pool(threads).unwrap();
            validate_table_with_pool(text.as_bytes(), Some(&pool)).unwrap().errors
        };
        let serial = validate(1);
        assert!(serial.len() > 3);
        assert_eq!(serial, validate(4));
        assert!(serial.is_sorted_by_key(|(at, _)| *at));
    }

    fn row(mv: &str, role: &str, tier: &str) -> Row {
        crate::book_tree::master_table::test_row(&[
            ("key", HIRATE_KEY.into()),
            ("ply", "1".into()),
            ("move", mv.into()),
            ("role", role.into()),
            ("source", "自由な出典".into()),
            ("evals", "-1,+2,3".into()),
            ("tier", tier.into()),
            ("since", "test".into()),
        ])
    }

    fn errors(rows: &[Row]) -> Vec<String> {
        validate_table(format_master(rows).as_bytes())
            .unwrap()
            .errors
            .into_iter()
            .map(|(_, message)| message)
            .collect()
    }

    #[test]
    fn needless_unpromotion_is_an_error_only_as_main_or_alt() {
        let line = |mv: &str, role: &str| {
            test_row(&[
                ("key", "4k4/7b1/9/9/9/9/9/9/4K4 w -".into()),
                ("ply", "2".into()),
                ("move", mv.into()),
                ("role", role.into()),
                ("source", "ext".into()),
                ("tier", "wide".into()),
                ("since", "test".into()),
            ])
        };
        let found = errors(&[line("2b7g+", "main"), line("2b7g", "alt")]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("不成") && found[0].contains("2b7g"), "{found:?}");
        assert!(errors(&[line("2b7g+", "main"), line("2b7g", "record")]).is_empty());
    }

    #[test]
    fn legal_move_validation_checks_the_full_usi_token() {
        let make_row = |mv, role| {
            let mut row = row(mv, role, "wide");
            row.set("key", "4k4/9/9/9/9/9/9/9/4K4 b P".into());
            row
        };
        let main = make_row("P*5e", "main");
        assert!(errors(std::slice::from_ref(&main)).is_empty());
        for invalid in ["P*5e+", "P*5e ", "5i5h+", "P*５e", "pass", "p*5e", "0000"] {
            let errors = errors(&[main.clone(), make_row(invalid, "record")]);
            assert_eq!(errors.len(), 1, "{invalid}: {errors:?}");
            assert!(errors[0].contains("合法手ではありません"), "{errors:?}");
        }
    }

    #[test]
    fn bench_is_valid_and_unplayed() {
        let rows = [row("7g7f", "main", "wide"), row("2g2f", "bench", "wide")];
        assert!(errors(&rows).is_empty());
        validate(&rows).unwrap();
        let (positions, unplayed) = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
        assert_eq!(unplayed, 1);
        assert_eq!(positions.values().next().unwrap().moves.len(), 1);
        assert!(validate(&[row("7g7f", "alt", "wide"), row("2g2f", "bench", "wide")]).is_err());
    }

    #[test]
    fn cli_dispatches_validate_without_modifying_input() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            master: super::super::MasterArgs,
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        for (role, success) in [("main", true), ("alt", false)] {
            let text = format_master(&[row("7g7f", role, "curated")]);
            std::fs::write(&path, &text).unwrap();
            let cli =
                Cli::try_parse_from(["book_mine", "validate", "--master", path.to_str().unwrap()])
                    .unwrap();
            assert_eq!(super::super::run_master(cli.master).is_ok(), success);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        assert!(Cli::try_parse_from(["book_mine", "validate"]).is_err());
    }

    #[test]
    fn validation_and_audit_reader_reject_the_same_invalid_evals() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        for evals in [
            "1.5,2e1",
            "2e1",
            " 20",
            "20 ",
            "1,",
            "2147483648",
            "-2147483649",
            "9223372036854775807,1",
            "-9223372036854775808,-1",
            "9223372036854775807,9223372036854775807",
        ] {
            let mut r = row("7g7f", "main", "wide");
            r.set("evals", evals.into());
            let text = format_master(&[r]);
            let report = validate_table(text.as_bytes()).unwrap();
            assert!(report.errors.iter().any(|(_, e)| e.contains("evals")), "{evals}: {report:?}");
            std::fs::write(&path, text).unwrap();
            assert!(read_master(&path).unwrap_err().to_string().contains("2 行目の evals"));
        }
        assert_eq!(mean_eval("2147483648,-2147483648").unwrap(), Some(0));
        assert_eq!(mean_eval("2147483647").unwrap(), Some(i32::MAX));
        assert_eq!(mean_eval("-2147483648").unwrap(), Some(i32::MIN));
    }

    #[test]
    fn invalid_utf8_is_reported_and_later_rows_are_checked() {
        let text = format_master(&[row("7g7f", "main", "wide")]);
        let (header, body) = text.split_once('\n').unwrap();
        for (bytes, at) in [
            ([header.as_bytes(), b"\n\xff\n", body.as_bytes(), b"bad\n"].concat(), 2),
            ([b"\xff\n".as_slice(), body.as_bytes(), b"bad\n"].concat(), 1),
        ] {
            let report = validate_table(bytes.as_slice()).unwrap();
            assert_eq!(report.errors.len(), 2, "{report:?}");
            assert_eq!(report.errors[0].1, format!("元データの {at} 行目: UTF-8 ではありません"));
            assert!(report.errors[1].1.contains("列の数"));
            assert!(
                read_rows(bytes.as_slice())
                    .and_then(|rows| rows.collect::<Result<Vec<_>>>())
                    .is_err()
            );
        }
        let bytes = [header.as_bytes(), b"\n\xff"].concat();
        assert_eq!(
            validate_table(bytes.as_slice())
                .unwrap()
                .errors
                .into_iter()
                .map(|(_, message)| message)
                .collect::<Vec<_>>(),
            ["元データの 2 行目: UTF-8 ではありません"]
        );
    }

    #[test]
    fn diagnostics_follow_line_order_and_preserve_order_within_a_line() {
        let mut first = row("7g7e", "alt", "curated");
        first.set("since", String::new());
        first.set("ply", "bad".into());
        let mut second = row("5i5h", "alt", "wide");
        second.set("key", "4k4/9/9/9/9/9/9/9/4K4 b -".into());
        second.set("evals", "bad".into());
        let found = errors(&[first, second]);
        assert_eq!(found.len(), 7, "{found:?}");
        for (message, expected) in found.iter().zip([
            "2 行目: since",
            "2 行目: ply",
            "all: main",
            "curated: main",
            "2 行目: 合法手",
            "3 行目: evals",
            "3 行目:",
        ]) {
            assert!(message.contains(expected), "{found:?}");
        }
        assert!(found[6].contains("all: main"));
    }

    #[test]
    fn malformed_rows_do_not_count_as_an_empty_table() {
        let text = format!("{}\nx\n", COLUMNS.join("\t"));
        let report = validate_table(text.as_bytes()).unwrap();
        assert_eq!(report.errors, [(2, "元データの 2 行目の列の数が違います".into())]);
        assert!(report.summary.is_empty());
    }

    #[test]
    fn validation_errors_do_not_write_a_summary_to_stdout() {
        let mut stdout = Vec::new();
        let report = ValidationReport {
            errors: vec![(2, "元データの 2 行目: evals が不正です".into())],
            summary: "positions=1, moves=1\n".into(),
        };
        assert!(write_validation_report(&report, &mut stdout).is_err());
        assert!(stdout.is_empty());
        let report =
            validate_table(format_master(&[row("7g7f", "main", "wide")]).as_bytes()).unwrap();
        write_validation_report(&report, &mut stdout).unwrap();
        assert_eq!(stdout, report.summary.as_bytes());
    }

    #[test]
    fn every_duplicate_illegal_move_has_a_line_number() {
        let found = errors(&[row("7g7e", "main", "wide"), row("7g7e", "record", "wide")]);
        assert_eq!(found.len(), 3);
        for at in [2, 3] {
            assert!(found.iter().any(|e| e.contains(&format!("{at} 行目: 合法手"))));
        }
    }

    #[test]
    fn line_endings_and_optional_promotion_are_validated() {
        let mut r = row("5d5c", "main", "wide");
        r.set("key", "4k4/9/9/4S4/9/9/9/9/4K4 b -".into());
        assert!(errors(&[r]).is_empty());
        let text = format_master(&[row("7g7f", "main", "wide")]);
        for text in [
            text.clone(),
            text.trim_end_matches('\n').to_owned(),
            text.replace('\n', "\r\n"),
        ] {
            assert!(validate_table(text.as_bytes()).unwrap().errors.is_empty());
        }
        let header = format!("{}\r", COLUMNS.join("\t"));
        assert!(
            validate_table(header.as_bytes())
                .unwrap()
                .errors
                .iter()
                .any(|(_, e)| e.contains("見出し"))
        );
    }

    #[test]
    fn rows_round_trip_preserves_bytes_and_column_order() {
        let rows = vec![row("7g7f", "main", "curated"), row("2g2f", "alt", "wide")];
        let text = format_master(&rows);
        assert_eq!(format_master(&parse_master(&text).unwrap()), text);
        assert_eq!(parse_master(&text).unwrap(), rows);
        assert_eq!(format_master(&parse_master(&text.replace('\n', "\r\n")).unwrap()), text);
        assert_eq!(format_nodes(1_000_000_000), "1e9");
        assert_eq!(format_nodes(230_000_000), "2.3e8");
    }

    #[test]
    fn valid_table_summary_includes_all_tiers_roles_and_sources() {
        let mut rows = vec![
            row("7g7f", "main", "curated"),
            row("2g2f", "alt", "wide"),
            row("5g5f", "record", "wide"),
        ];
        rows[0].set("ply", String::new());
        rows[1].set("evals", String::new());
        rows[1].set("cond", String::new());
        rows[1].set("value_kind", String::new());
        let report = validate_table(format_master(&rows).as_bytes()).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(
            report.summary,
            "positions=1, moves=3\ntier curated: positions=1, moves=1\ntier wide: positions=1, moves=2\nrole alt: 1\nrole bench: 0\nrole main: 1\nrole record: 1\nsource 自由な出典: 3\n"
        );
        assert!(errors(&[row("7g7f", "record", "curated")]).is_empty());
    }

    #[test]
    fn ply_must_match_the_side_to_move_and_may_stay_empty() {
        use super::super::master_table::ply_side_mismatch;
        let white = "lnsgk1snl/1r4g2/p1pppp1p1/6p1p/1p7/2P4P1/PPSPPPP1P/2GK3R1/LN3GSNL w Bb";
        assert!(ply_side_mismatch(white, "13").unwrap().contains("後手番の局面なのに 13 手目"));
        assert_eq!(ply_side_mismatch(white, "14"), None);
        assert_eq!(ply_side_mismatch(HIRATE_KEY, "1"), None);
        assert_eq!(ply_side_mismatch(HIRATE_KEY, ""), None);
        for bad in ["0", "00", "2", "-1", "+1", " 1", "abc", "１"] {
            assert!(ply_side_mismatch(HIRATE_KEY, bad).is_some(), "{bad:?}");
        }
        assert_eq!(ply_side_mismatch(HIRATE_KEY, "18446744073709551617"), None);
        assert!(ply_side_mismatch(white, "18446744073709551617").is_some());
    }

    #[test]
    fn rejects_each_invalid_field() {
        for (column, value, expected) in [
            ("since", " \t", "列の数"),
            ("since", "  ", "since"),
            ("note", "a\rb", "CR"),
            ("note", "a\nb", "列の数"),
            ("role", "other", "role"),
            ("tier", "other", "tier"),
            ("ply", "-1", "ply"),
            ("ply", "+1", "ply"),
            ("ply", "１", "ply"),
            ("ply", " 1", "ply"),
            ("evals", "NaN", "evals"),
            ("evals", "inf", "evals"),
            ("evals", "1,", "evals"),
            ("evals", "1,,2", "evals"),
            ("move", "resign", "合法手"),
            ("move", "7g7e", "合法手"),
            ("move", "P*5e", "合法手"),
            ("key", "bad b -", "key"),
            ("key", "9/9/9/9/9/9/9/9/4K4 b -", "key"),
            ("key", "4k4/9/9/9/9/9/9/9/4K4 b - 1", "key"),
            ("key", "4k4/9/9/9/9/9/9/9/4K4 x -", "key"),
            ("key", "4k4/9/9/9/9/9/9/9/4K4 b 0P", "key"),
            ("key", "4k4/9/9/9/9/9/9/9/4K4 b 1P", "正規形"),
            ("key", "4k4/9/9/9/9/9/9/9/4K4  b -", "正規形"),
        ] {
            let mut r = row("7g7f", "main", "curated");
            r.set(column, value.into());
            let found = errors(&[r]);
            assert!(found.iter().any(|e| e.contains(expected)), "{column}={value:?}: {found:?}");
            assert!(found.iter().all(|e| e.contains("行目")), "{found:?}");
        }
    }

    #[test]
    fn rejects_header_column_count_and_empty_table() {
        for text in [String::new(), COLUMNS.join("\t"), "wrong\nx\n".into()] {
            assert!(!validate_table(text.as_bytes()).unwrap().errors.is_empty());
        }
        let text = format!(
            "wrong\n{}",
            format_master(&[row("7g7f", "main", "wide")]).split_once('\n').unwrap().1
        );
        let report = validate_table(text.as_bytes()).unwrap();
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].1.contains("1 行目"));
    }

    #[test]
    fn reports_every_independent_error_and_both_main_scopes() {
        let mut r = row("7g7e", "alt", "curated");
        r.set("since", "".into());
        r.set("ply", "bad".into());
        r.set("evals", "bad".into());
        let report = errors(&[r, row("2g2e", "record", "wide")]);
        for expected in [
            "2 行目: since",
            "2 行目: ply",
            "2 行目: evals",
            "all: main",
            "curated: main",
            "2 行目: 合法手",
            "3 行目: 合法手",
        ] {
            assert!(report.iter().any(|e| e.contains(expected)), "{report:?}");
        }
        assert_eq!(report.len(), 7);
        let duplicate = errors(&[
            row("7g7f", "main", "wide"),
            row("7g7f", "record", "curated"),
        ]);
        assert_eq!(duplicate.len(), 1);
        assert!(duplicate[0].contains("3 行目") && duplicate[0].contains("2 行目"));
        let curated = errors(&[row("7g7f", "main", "wide"), row("2g2f", "alt", "curated")]);
        assert_eq!(curated.len(), 1);
        assert!(curated[0].contains("curated: main"));
        let mains = errors(&[
            row("7g7f", "main", "curated"),
            row("2g2f", "main", "curated"),
        ]);
        assert_eq!(mains.len(), 2);
    }

    #[test]
    fn legacy_readers_keep_distinct_validation_and_error_text() {
        let mut record = row("7g7f", "record", "curated");
        record.set("evals", "bad".into());
        let rows = [row("7g7f", "main", "wide"), record];
        let text = format_master(&rows);
        assert!(parse_master(&text).is_ok());
        assert_eq!(parse_master_rows(text.as_bytes()).unwrap().1, 1);
        assert!(validate(&rows).is_err());
        assert!(!errors(&rows).is_empty());
        let mut main = row("7g7f", "main", "curated");
        main.set("ply", "".into());
        let text = format_master(&[main]);
        assert!(parse_master(&text).is_ok());
        assert_eq!(parse_master_rows(text.as_bytes()).unwrap().0[HIRATE_KEY].ply, "");
        let text = format_master(&[row("7g7f", "main", "wide"), row("2g2f", "main", "wide")]);
        assert_eq!(
            parse_master_rows(text.as_bytes()).unwrap_err().to_string(),
            "元データの 3 行目: 局面に main が 2 つあります"
        );
        let mut r = row("7g7f", "main", "wide");
        r.set("note", "a\rb".into());
        assert!(parse_master(&format_master(&[r])).is_ok());
        assert_eq!(parse_master("wrong").unwrap_err().to_string(), "元データの見出しが違います");
        let text = format!("{}\nx\n", COLUMNS.join("\t"));
        assert_eq!(
            parse_master(&text).unwrap_err().to_string(),
            "元データの 2 行目の列の数が違います"
        );
        let text = format_master(&[row("7g7f", "bad", "wide")]);
        assert_eq!(
            parse_master(&text).unwrap_err().to_string(),
            "元データの 2 行目の role が不正です"
        );
    }
    #[test]
    fn metadata_structure_is_checked_by_every_reader() {
        for (evals, cond, kind, lineage, valid) in [
            ("", "", "", "", true),
            ("+5", "engine-1.a_b", "single", "book:x@abc,plan:手順", true),
            ("1,2", "mixed", "mean:2", "", true),
            ("1", "unknown", "tree:1", "", true),
            ("1,2,3", "unknown", "unknown", "", true),
            ("", "unknown", "", "", false),
            ("", "", "single", "", false),
            ("1", "", "single", "", false),
            ("1", "a b", "single", "", false),
            ("1", "条件", "single", "", false),
            ("1", "ok", "", "", false),
            ("1,2", "ok", "single", "", false),
            ("1", "ok", "mean:1", "", false),
            ("1,2", "ok", "mean:3", "", false),
            ("1,2", "ok", "mean:+2", "", false),
            ("1", "ok", "tree:0", "", false),
            ("1,2", "ok", "tree:2", "", false),
            ("1", "ok", "tree:-1", "", false),
            ("1", "ok", "tree:999999999999999999999999", "", true),
            ("1", "ok", "other", "", false),
            ("1", "ok", "single", "old", false),
            ("1", "ok", "single", "Book:x", false),
            ("1", "ok", "single", "0book:x", false),
            ("1", "ok", "single", "book:", false),
            ("1", "ok", "single", "book:a b", false),
            ("1", "ok", "single", "book:a　b", false),
            ("1", "ok", "single", "book:a,", false),
        ] {
            let mut r = row("7g7f", "main", "wide");
            for (field, value) in [
                ("evals", evals),
                ("cond", cond),
                ("value_kind", kind),
                ("lineage", lineage),
            ] {
                r.set(field, value.into());
            }
            let text = format_master(std::slice::from_ref(&r));
            assert_eq!(errors(std::slice::from_ref(&r)).is_empty(), valid, "{text}");
            assert_eq!(parse_master(&text).is_ok(), valid, "{text}");
            assert_eq!(parse_master_rows(text.as_bytes()).is_ok(), valid, "{text}");
            assert_eq!(validate(&[r]).is_ok(), valid, "{text}");
        }
    }

    #[test]
    fn old_header_requires_migration_and_empty_main_ply_is_not_missing() {
        let old = COLUMNS
            .iter()
            .filter(|c| !["cond", "value_kind"].contains(c))
            .copied()
            .collect::<Vec<_>>()
            .join("\t");
        assert!(parse_master(&old).unwrap_err().to_string().contains("移行"));
        assert!(validate_table(old.as_bytes()).unwrap().errors[0].1.contains("移行"));
        let mut first = row("7g7f", "main", "wide");
        first.set("ply", "".into());
        let text = format_master(std::slice::from_ref(&first));
        assert!(parse_master_rows(text.as_bytes()).is_ok());
        let text = format_master(&[first, row("2g2f", "main", "wide")]);
        assert!(
            parse_master_rows(text.as_bytes())
                .unwrap_err()
                .to_string()
                .contains("main が 2 つ")
        );
    }
}
