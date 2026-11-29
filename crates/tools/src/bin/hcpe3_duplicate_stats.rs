use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::Parser;
use regex::Regex;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_dl::{features::make_move_label, tokens::encode};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tools::hcpe3::{
    GameHeader, GameRecord, InvalidGame, MAX_LEGAL_MOVES, find_legal_move, read_game, source_label,
    start_position,
};
use tools::packed_sfen::hcpe_result_to_stm;

const ROW_SIZE: usize = 24;
const PLY_BANDS: usize = 16;
const OCCURRENCE_BUCKETS: [(u64, &str); 8] = [
    (1, "1"),
    (2, "2"),
    (4, "3-4"),
    (8, "5-8"),
    (16, "9-16"),
    (32, "17-32"),
    (64, "33-64"),
    (u64::MAX, "65+"),
];
const EVAL_SPREAD_BUCKETS: [(u32, &str); 6] = [
    (0, "0"),
    (99, "1-99"),
    (299, "100-299"),
    (999, "300-999"),
    (2999, "1000-2999"),
    (u32::MAX, "3000+"),
];

#[derive(Parser)]
#[command(about = "HCPE3 を再生し、同一局面の重複率と教師ラベルの衝突率を JSON で標準出力へ書く")]
struct Args {
    /// HCPE3 ファイル。
    #[arg(required = true, value_name = "HCPE3")]
    inputs: Vec<PathBuf>,
    /// 重複局面を分母とする勝敗と最多訪問手の衝突率を含める。
    #[arg(long)]
    conflict_rates: bool,
    /// 一時区画を置くディレクトリ。再分割中は学習行 1 件につき最大 48 バイトを使う。
    #[arg(long)]
    work_dir: PathBuf,
    /// 一時区画の数。大きな区画は再分割する。
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..=4096))]
    partitions: u32,
    /// 系列名をファイル名から取り出す正規表現。最初の capture（無ければ一致全体）を系列名にする。
    /// 省略時は入力パスごとに 1 系列。
    #[arg(long)]
    source_pattern: Option<Regex>,
    /// 手数帯の幅。対局の最初の局面を 0 手目とし、16 番目以降の帯は最後の帯にまとめる。
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u16).range(1..))]
    ply_band_width: u16,
    /// 非合法な実着手・候補手、または重複候補を含む対局を除外する。
    #[arg(long)]
    skip_invalid_games: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Row {
    position: u128,
    source: u16,
    band: u8,
    outcome: i8,
    best_move: u16,
    eval: i16,
}

impl Row {
    fn to_bytes(self) -> [u8; ROW_SIZE] {
        let mut bytes = [0u8; ROW_SIZE];
        bytes[..16].copy_from_slice(&self.position.to_le_bytes());
        bytes[16..18].copy_from_slice(&self.source.to_le_bytes());
        bytes[18] = self.band;
        bytes[19] = self.outcome.to_le_bytes()[0];
        bytes[20..22].copy_from_slice(&self.best_move.to_le_bytes());
        bytes[22..24].copy_from_slice(&self.eval.to_le_bytes());
        bytes
    }

    fn from_bytes(bytes: &[u8; ROW_SIZE]) -> Self {
        let mut position = [0u8; 16];
        position.copy_from_slice(&bytes[..16]);
        Self {
            position: u128::from_le_bytes(position),
            source: u16::from_le_bytes([bytes[16], bytes[17]]),
            band: bytes[18],
            outcome: i8::from_le_bytes([bytes[19]]),
            best_move: u16::from_le_bytes([bytes[20], bytes[21]]),
            eval: i16::from_le_bytes([bytes[22], bytes[23]]),
        }
    }
}

/// 対局を再生し、正の訪問数を持つ局面ごとに 1 行を `rows` へ積む。
fn replay_game(
    header: &GameHeader,
    record: &GameRecord,
    source: u16,
    band_width: u16,
    rows: &mut Vec<Row>,
) -> Result<()> {
    let mut position = start_position(&header.hcp)?;
    position.try_reserve_move_history(record.plies.len())?;
    let mut legal_moves = MoveList::new();
    let mut seen = Vec::with_capacity(MAX_LEGAL_MOVES);
    for (number, ply) in record.plies.iter().enumerate() {
        legal_moves.set_len(0);
        generate_legal_all(&position, &mut legal_moves);
        let selected = find_legal_move(&legal_moves, ply.move16)
            .ok_or_else(|| InvalidGame(format!("{} 手目の実着手が非合法です", number + 1)))?;
        let side = position.side_to_move();
        seen.clear();
        let mut best: Option<(u16, u16)> = None;
        for &(requested, visits) in record.candidates(ply) {
            if visits == 0 {
                continue;
            }
            let legal = find_legal_move(&legal_moves, requested)
                .ok_or_else(|| InvalidGame(format!("{} 手目の候補手が非合法です", number + 1)))?;
            let label = u16::try_from(make_move_label(legal, side))?;
            ensure!(
                !seen.contains(&label),
                InvalidGame(format!("{} 手目の候補手が重複しています", number + 1))
            );
            seen.push(label);
            if best.is_none_or(|(_, most)| visits > most) {
                best = Some((label, visits));
            }
        }
        if let Some((best_move, _)) = best {
            let digest = Sha256::digest(encode(&position)?);
            let mut key = [0u8; 16];
            key.copy_from_slice(&digest[..16]);
            let band = (number / usize::from(band_width)).min(PLY_BANDS - 1);
            rows.push(Row {
                position: u128::from_be_bytes(key),
                source,
                band: u8::try_from(band)?,
                outcome: hcpe_result_to_stm(header.result, side).context("不正な手番基準の勝敗")?,
                best_move,
                eval: ply.eval,
            });
        }
        let gives_check = position.gives_check(selected);
        position.do_move(selected, gives_check);
    }
    Ok(())
}

struct Partitions {
    dir: TempDir,
    writers: Vec<BufWriter<File>>,
}

impl Partitions {
    fn create(parent: &Path, count: u32) -> Result<Self> {
        let dir = tempfile::Builder::new()
            .prefix("hcpe3_duplicate_stats.")
            .tempdir_in(parent)
            .with_context(|| format!("{} に一時ディレクトリを作れません", parent.display()))?;
        let mut writers = Vec::new();
        for index in 0..count {
            let path = Self::path(dir.path(), index);
            let file =
                File::create(&path).with_context(|| format!("{} を作れません", path.display()))?;
            writers.push(BufWriter::new(file));
        }
        Ok(Self { dir, writers })
    }

    fn path(dir: &Path, index: u32) -> PathBuf {
        dir.join(format!("{index:04}.rows"))
    }

    fn push(&mut self, row: Row) -> io::Result<()> {
        let index = (((row.position >> 96) * self.writers.len() as u128) >> 32) as usize;
        self.writers[index].write_all(&row.to_bytes())
    }

    /// 区画を 1 つずつ読み、局面ごとにまとめて `stats` に数える。
    fn summarize(self, stats: &mut Stats) -> Result<()> {
        let count = u32::try_from(self.writers.len())?;
        for mut writer in self.writers {
            writer.flush()?;
        }
        for index in 0..count {
            summarize_file(&Self::path(self.dir.path(), index), stats, 1 << 20)?;
        }
        Ok(())
    }
}

fn scan(path: &Path, mut accept: impl FnMut(Row) -> Result<()>) -> Result<()> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut bytes = [0; ROW_SIZE];
    while !reader.fill_buf()?.is_empty() {
        reader.read_exact(&mut bytes)?;
        accept(Row::from_bytes(&bytes))?;
    }
    Ok(())
}

#[derive(Default)]
struct Group {
    first: Option<Row>,
    count: u64,
    outcome_conflict: bool,
    best_move_conflict: bool,
    shared: bool,
    low: i16,
    high: i16,
}

impl Group {
    fn add(&mut self, row: Row) {
        let first = *self.first.get_or_insert(row);
        if self.count == 0 {
            self.low = row.eval;
            self.high = row.eval;
        }
        self.count += 1;
        self.low = self.low.min(row.eval);
        self.high = self.high.max(row.eval);
        self.outcome_conflict |= row.outcome != first.outcome;
        self.best_move_conflict |= row.best_move != first.best_move;
        self.shared |= row.source != first.source;
    }
}

#[derive(Default)]
struct Subgroups {
    sources: BTreeMap<u16, Group>,
    bands: BTreeMap<u8, Group>,
}

impl Subgroups {
    fn add(&mut self, row: Row) {
        self.sources.entry(row.source).or_default().add(row);
        self.bands.entry(row.band).or_default().add(row);
    }

    fn finish(&self, stats: &mut Stats) {
        for (&source, group) in &self.sources {
            stats.sources[usize::from(source)].within.get_or_insert_default().add(group);
        }
        for (&band, group) in &self.bands {
            stats.ply_bands[usize::from(band)].within.get_or_insert_default().add(group);
        }
    }
}

#[derive(Default, Serialize)]
struct WithinGroup {
    unique_positions: u64,
    duplicated_positions: u64,
    outcome_conflict_positions: u64,
    best_move_conflict_positions: u64,
    outcome_conflict_rate: f64,
    best_move_conflict_rate: f64,
    occurrences: [u64; OCCURRENCE_BUCKETS.len()],
    duplicated_position_eval_spread: [u64; EVAL_SPREAD_BUCKETS.len()],
}

impl WithinGroup {
    fn add(&mut self, group: &Group) {
        self.unique_positions += 1;
        self.occurrences[OCCURRENCE_BUCKETS.partition_point(|&(upper, _)| upper < group.count)] +=
            1;
        if group.count > 1 {
            self.duplicated_positions += 1;
            self.outcome_conflict_positions += u64::from(group.outcome_conflict);
            self.best_move_conflict_positions += u64::from(group.best_move_conflict);
            self.outcome_conflict_rate =
                self.outcome_conflict_positions as f64 / self.duplicated_positions as f64;
            self.best_move_conflict_rate =
                self.best_move_conflict_positions as f64 / self.duplicated_positions as f64;
            let spread = u32::from(group.high.abs_diff(group.low));
            self.duplicated_position_eval_spread
                [EVAL_SPREAD_BUCKETS.partition_point(|&(upper, _)| upper < spread)] += 1;
        }
    }
}

fn summarize_file(path: &Path, stats: &mut Stats, limit: usize) -> Result<()> {
    if std::fs::metadata(path)?.len() <= (limit * ROW_SIZE) as u64 {
        let mut rows = Vec::new();
        scan(path, |row| {
            rows.push(row);
            Ok(())
        })?;
        rows.sort_unstable_by_key(|row| row.position);
        for slice in rows.chunk_by(|a, b| a.position == b.position) {
            let mut group = Group::default();
            let mut subgroups = Subgroups::default();
            for &row in slice {
                group.add(row);
                if stats.within_groups {
                    subgroups.add(row);
                }
            }
            subgroups.finish(stats);
            stats.add_position(&group);
            for &row in slice {
                stats.add_row(row, &group);
            }
        }
    } else {
        let mut differences = 0;
        let mut group = Group::default();
        scan(path, |row| {
            group.add(row);
            if let Some(first) = group.first {
                differences |= first.position ^ row.position;
            }
            Ok(())
        })?;
        if differences == 0 {
            stats.add_position(&group);
            let mut subgroups = Subgroups::default();
            scan(path, |row| {
                stats.add_row(row, &group);
                if stats.within_groups {
                    subgroups.add(row);
                }
                Ok(())
            })?;
            subgroups.finish(stats);
        } else {
            let bit = 1u128 << (127 - differences.leading_zeros());
            let dir = tempfile::tempdir_in(path.parent().context("一時区画の親がありません")?)?;
            let paths = [dir.path().join("0"), dir.path().join("1")];
            let mut writers = [
                BufWriter::new(File::create(&paths[0])?),
                BufWriter::new(File::create(&paths[1])?),
            ];
            scan(path, |row| {
                writers[usize::from(row.position & bit != 0)].write_all(&row.to_bytes())?;
                Ok(())
            })?;
            for mut writer in writers {
                writer.flush()?;
            }
            std::fs::remove_file(path)?;
            for child in paths {
                summarize_file(&child, stats, limit)?;
            }
            return Ok(());
        }
    }
    std::fs::remove_file(path)?;
    Ok(())
}

#[derive(Clone, Default, Serialize)]
struct RowCounts {
    rows: u64,
    rows_in_duplicated_positions: u64,
    outcome_conflict_rows: u64,
    best_move_conflict_rows: u64,
}

impl RowCounts {
    fn add(&mut self, duplicated: bool, outcome_conflict: bool, best_move_conflict: bool) {
        self.rows += 1;
        self.rows_in_duplicated_positions += u64::from(duplicated);
        self.outcome_conflict_rows += u64::from(outcome_conflict);
        self.best_move_conflict_rows += u64::from(best_move_conflict);
    }
}

#[derive(Serialize)]
struct SourceStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    within: Option<WithinGroup>,
    source: String,
    games: u64,
    rejected_games: u64,
    #[serde(flatten)]
    counts: RowCounts,
    rows_in_positions_shared_with_other_sources: u64,
}

#[derive(Serialize)]
struct BandStats {
    #[serde(skip_serializing_if = "Option::is_none")]
    within: Option<WithinGroup>,
    plies: String,
    #[serde(flatten)]
    counts: RowCounts,
}

#[derive(Serialize)]
struct OccurrenceBucket {
    occurrences: &'static str,
    positions: u64,
    rows: u64,
}

#[derive(Serialize)]
struct EvalSpreadBucket {
    eval_spread: &'static str,
    positions: u64,
}

#[derive(Serialize)]
struct Stats {
    #[serde(skip)]
    within_groups: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome_conflict_rate: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    best_move_conflict_rate: Option<f64>,
    unique_positions: u64,
    duplicate_rate: f64,
    duplicated_positions: u64,
    outcome_conflict_positions: u64,
    best_move_conflict_positions: u64,
    #[serde(flatten)]
    counts: RowCounts,
    occurrences: Vec<OccurrenceBucket>,
    duplicated_position_eval_spread: Vec<EvalSpreadBucket>,
    sources: Vec<SourceStats>,
    ply_bands: Vec<BandStats>,
}

impl Stats {
    fn new(band_width: u16) -> Self {
        let width = usize::from(band_width);
        let ply_bands = (0..PLY_BANDS)
            .map(|band| BandStats {
                within: None,
                plies: if band + 1 == PLY_BANDS {
                    format!("{}+", band * width)
                } else {
                    format!("{}-{}", band * width, (band + 1) * width - 1)
                },
                counts: RowCounts::default(),
            })
            .collect();
        Self {
            within_groups: false,
            outcome_conflict_rate: None,
            best_move_conflict_rate: None,
            unique_positions: 0,
            duplicate_rate: 0.0,
            duplicated_positions: 0,
            outcome_conflict_positions: 0,
            best_move_conflict_positions: 0,
            counts: RowCounts::default(),
            occurrences: OCCURRENCE_BUCKETS
                .iter()
                .map(|&(_, occurrences)| OccurrenceBucket {
                    occurrences,
                    positions: 0,
                    rows: 0,
                })
                .collect(),
            duplicated_position_eval_spread: EVAL_SPREAD_BUCKETS
                .iter()
                .map(|&(_, eval_spread)| EvalSpreadBucket {
                    eval_spread,
                    positions: 0,
                })
                .collect(),
            sources: Vec::new(),
            ply_bands,
        }
    }

    fn source_index(&mut self, label: &str) -> Result<u16> {
        let index = match self.sources.iter().position(|source| source.source == label) {
            Some(index) => index,
            None => {
                self.sources.push(SourceStats {
                    within: None,
                    source: label.to_owned(),
                    games: 0,
                    rejected_games: 0,
                    counts: RowCounts::default(),
                    rows_in_positions_shared_with_other_sources: 0,
                });
                self.sources.len() - 1
            }
        };
        u16::try_from(index).context("系列の数が多すぎます")
    }

    fn add_position(&mut self, group: &Group) {
        let occurrences = group.count;
        let duplicated = occurrences > 1;
        let outcome_conflict = group.outcome_conflict;
        let best_move_conflict = group.best_move_conflict;
        self.unique_positions += 1;
        self.duplicated_positions += u64::from(duplicated);
        self.outcome_conflict_positions += u64::from(outcome_conflict);
        self.best_move_conflict_positions += u64::from(best_move_conflict);
        let bucket = OCCURRENCE_BUCKETS
            .iter()
            .position(|&(upper, _)| occurrences <= upper)
            .unwrap_or(OCCURRENCE_BUCKETS.len() - 1);
        self.occurrences[bucket].positions += 1;
        self.occurrences[bucket].rows += occurrences;
        if duplicated {
            let spread = group.high.abs_diff(group.low) as u32;
            let bucket = EVAL_SPREAD_BUCKETS
                .iter()
                .position(|&(upper, _)| spread <= upper)
                .unwrap_or(EVAL_SPREAD_BUCKETS.len() - 1);
            self.duplicated_position_eval_spread[bucket].positions += 1;
        }
    }

    fn add_row(&mut self, row: Row, group: &Group) {
        let duplicated = group.count > 1;
        let outcome_conflict = group.outcome_conflict;
        let best_move_conflict = group.best_move_conflict;
        let shared = group.shared;
        self.counts.add(duplicated, outcome_conflict, best_move_conflict);
        self.ply_bands[usize::from(row.band)].counts.add(
            duplicated,
            outcome_conflict,
            best_move_conflict,
        );
        let source = &mut self.sources[usize::from(row.source)];
        source.counts.add(duplicated, outcome_conflict, best_move_conflict);
        source.rows_in_positions_shared_with_other_sources += u64::from(shared);
    }

    fn finish(&mut self) {
        if self.within_groups {
            let denominator = self.duplicated_positions.max(1) as f64;
            self.outcome_conflict_rate = Some(self.outcome_conflict_positions as f64 / denominator);
            self.best_move_conflict_rate =
                Some(self.best_move_conflict_positions as f64 / denominator);
        }
        if self.counts.rows > 0 {
            self.duplicate_rate = 1.0 - self.unique_positions as f64 / self.counts.rows as f64;
        }
    }
}

fn collect(
    mut input: impl Read,
    name: &str,
    source: u16,
    args: &Args,
    stats: &mut Stats,
    partitions: &mut Partitions,
) -> Result<()> {
    let mut record = GameRecord::default();
    let mut rows = Vec::new();
    let mut number = 1u64;
    loop {
        let context = || format!("{name} の対局 {number}");
        let Some(header) = read_game(&mut input, &mut record).with_context(context)? else {
            return Ok(());
        };
        rows.clear();
        match replay_game(&header, &record, source, args.ply_band_width, &mut rows) {
            Ok(()) => {
                for &row in &rows {
                    partitions.push(row)?;
                }
                stats.sources[usize::from(source)].games += 1;
            }
            Err(error) if args.skip_invalid_games && error.is::<InvalidGame>() => {
                eprintln!("{}: {error}", context());
                stats.sources[usize::from(source)].rejected_games += 1;
            }
            Err(error) => return Err(error).with_context(context),
        }
        number += 1;
    }
}

fn run(args: &Args) -> Result<Stats> {
    // 一時区画を書き始める前に、全入力の系列名と存在を確かめる。
    let mut stats = Stats::new(args.ply_band_width);
    stats.within_groups = args.conflict_rates;
    let mut sources = Vec::with_capacity(args.inputs.len());
    for input in &args.inputs {
        sources.push(stats.source_index(&source_label(input, args.source_pattern.as_ref())?)?);
        ensure!(input.is_file(), "{} はファイルではありません", input.display());
    }
    let mut partitions = Partitions::create(&args.work_dir, args.partitions)?;
    for (input, &source) in args.inputs.iter().zip(&sources) {
        let name = input.to_string_lossy();
        let file = File::open(input).with_context(|| format!("{name} を開けません"))?;
        collect(BufReader::new(file), &name, source, args, &mut stats, &mut partitions)?;
        eprintln!("{name} を読みました");
    }
    partitions.summarize(&mut stats)?;
    stats.finish();

    Ok(stats)
}

fn main() -> Result<()> {
    let args = Args::parse();
    let stats = run(&args)?;
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &stats)?;
    output.write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use rshogi_core::position::Position;
    use rshogi_core::types::Move;
    use tools::packed_sfen::{move_to_hcpe_move16, pack_position_hcp};

    struct PlySpec<'a> {
        played: &'a str,
        eval: i16,
        visits: &'a [(&'a str, u16)],
    }

    fn ply<'a>(played: &'a str, eval: i16, visits: &'a [(&'a str, u16)]) -> PlySpec<'a> {
        PlySpec {
            played,
            eval,
            visits,
        }
    }

    fn move_code(usi: &str) -> u16 {
        move_to_hcpe_move16(Move::from_usi(usi).unwrap())
    }

    fn game(result: u8, plies: &[PlySpec]) -> Vec<u8> {
        let mut position = Position::new();
        position.set_hirate();
        let mut bytes = pack_position_hcp(&position).to_vec();
        bytes.extend_from_slice(&u16::try_from(plies.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(&[result, 0]);
        for spec in plies {
            bytes.extend_from_slice(&move_code(spec.played).to_le_bytes());
            bytes.extend_from_slice(&spec.eval.to_le_bytes());
            bytes.extend_from_slice(&u16::try_from(spec.visits.len()).unwrap().to_le_bytes());
            for &(candidate, count) in spec.visits {
                bytes.extend_from_slice(&move_code(candidate).to_le_bytes());
                bytes.extend_from_slice(&count.to_le_bytes());
            }
        }
        bytes
    }

    fn args(inputs: Vec<PathBuf>, work_dir: &Path, partitions: u32) -> Args {
        Args {
            conflict_rates: false,
            inputs,
            work_dir: work_dir.to_owned(),
            partitions,
            source_pattern: Some(Regex::new(r"^([a-z]+)").unwrap()),
            ply_band_width: 1,
            skip_invalid_games: false,
        }
    }

    fn write(dir: &Path, name: &str, games: &[Vec<u8>]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, games.concat()).unwrap();
        path
    }

    fn fixture(dir: &Path) -> Vec<PathBuf> {
        // 初期局面が 3 回（先手勝ち 2 回・後手勝ち 1 回、最多訪問手は 7g7f が 2 回・2g2f が 1 回）、
        // 7g7f 後の局面が 2 回（勝敗は同じ、最多訪問手は 3c3d と 8c8d）、2g2f 後の局面が 1 回。
        let first = game(
            1,
            &[
                ply("7g7f", 100, &[("7g7f", 10), ("2g2f", 5)]),
                ply("3c3d", -50, &[("3c3d", 7)]),
            ],
        );
        let second = game(
            1,
            &[
                ply("7g7f", 150, &[("2g2f", 3), ("7g7f", 9)]),
                ply("8c8d", -50, &[("8c8d", 7), ("3c3d", 7)]),
            ],
        );
        let third = game(
            2,
            &[
                ply("2g2f", -300, &[("2g2f", 8)]),
                ply("3c3d", 0, &[("3c3d", 1)]),
                ply("7g7f", 0, &[("7g7f", 0)]),
            ],
        );
        vec![
            write(dir, "alpha-1.hcpe3", &[first]),
            write(dir, "alpha-2.hcpe3", &[second]),
            write(dir, "beta-1.hcpe3", &[third]),
        ]
    }

    #[test]
    fn counts_planted_duplicates_and_label_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let stats = run(&args(fixture(dir.path()), dir.path(), 4)).unwrap();

        assert_eq!(stats.counts.rows, 6);
        assert_eq!(stats.unique_positions, 3);
        assert_eq!(stats.duplicate_rate, 0.5);
        assert_eq!(stats.duplicated_positions, 2);
        assert_eq!(stats.counts.rows_in_duplicated_positions, 5);
        assert_eq!(stats.outcome_conflict_positions, 1);
        assert_eq!(stats.counts.outcome_conflict_rows, 3);
        assert_eq!(stats.best_move_conflict_positions, 2);
        assert_eq!(stats.counts.best_move_conflict_rows, 5);
        let occurrences: Vec<_> =
            stats.occurrences.iter().map(|bucket| (bucket.positions, bucket.rows)).collect();
        assert_eq!(occurrences[..3], [(1, 1), (1, 2), (1, 3)]);
        let spread: Vec<_> = stats
            .duplicated_position_eval_spread
            .iter()
            .map(|bucket| bucket.positions)
            .collect();
        assert_eq!(spread, [1, 0, 0, 1, 0, 0]);

        assert_eq!(stats.sources.len(), 2);
        let alpha = &stats.sources[0];
        assert_eq!((alpha.source.as_str(), alpha.games, alpha.counts.rows), ("alpha", 2, 4));
        assert_eq!(alpha.counts.rows_in_duplicated_positions, 4);
        assert_eq!(alpha.rows_in_positions_shared_with_other_sources, 2);
        assert_eq!(alpha.counts.outcome_conflict_rows, 2);
        let beta = &stats.sources[1];
        assert_eq!((beta.source.as_str(), beta.games, beta.counts.rows), ("beta", 1, 2));
        assert_eq!(beta.counts.rows_in_duplicated_positions, 1);
        assert_eq!(beta.rows_in_positions_shared_with_other_sources, 1);

        assert_eq!(stats.ply_bands[0].plies, "0-0");
        assert_eq!(stats.ply_bands[0].counts.rows, 3);
        assert_eq!(stats.ply_bands[1].counts.rows, 3);
        assert_eq!(stats.ply_bands[1].counts.rows_in_duplicated_positions, 2);
        assert_eq!(stats.ply_bands[2].counts.rows, 0);
        assert_eq!(stats.ply_bands[PLY_BANDS - 1].plies, "15+");
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            entry.unwrap().path().extension().is_some_and(|extension| extension == "hcpe3")
        }));
    }

    #[test]
    fn output_does_not_depend_on_partition_count_or_repetition() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = fixture(dir.path());
        let json = |partitions| {
            let stats = run(&args(inputs.clone(), dir.path(), partitions)).unwrap();
            serde_json::to_string(&stats).unwrap()
        };
        let single = json(1);
        assert_eq!(
            format!("{:x}", Sha256::digest(single.as_bytes())),
            "544f977e2c45823fcd057806feab41d1ed8b06dac088dc32a4bb6ff91cd5370a"
        );
        assert_eq!(single, json(1));
        assert_eq!(single, json(64));
    }

    #[test]
    fn rejects_or_skips_invalid_games_as_a_whole() {
        let dir = tempfile::tempdir().unwrap();
        let good = game(1, &[ply("7g7f", 0, &[("7g7f", 4)])]);
        let illegal_candidate = game(
            1,
            &[
                ply("7g7f", 0, &[("7g7f", 4)]),
                ply("3c3d", 0, &[("7g7f", 1)]),
            ],
        );
        let duplicated = game(1, &[ply("7g7f", 0, &[("7g7f", 4), ("7g7f", 2)])]);
        let input = write(dir.path(), "alpha.hcpe3", &[illegal_candidate, duplicated, good]);
        let mut args = args(vec![input], dir.path(), 2);
        let error = run(&args).err().unwrap();
        assert!(format!("{error:#}").contains("対局 1"), "{error:#}");

        args.skip_invalid_games = true;
        let stats = run(&args).unwrap();
        assert_eq!(stats.counts.rows, 1);
        assert_eq!((stats.sources[0].games, stats.sources[0].rejected_games), (1, 2));
    }

    #[test]
    fn rejects_truncated_input_and_unmatched_source_pattern() {
        let dir = tempfile::tempdir().unwrap();
        let mut truncated = game(1, &[ply("7g7f", 0, &[("7g7f", 4)])]);
        truncated.pop();
        let mut args = args(vec![write(dir.path(), "alpha.hcpe3", &[truncated])], dir.path(), 2);
        args.skip_invalid_games = true;
        assert!(run(&args).is_err());

        let good = game(1, &[ply("7g7f", 0, &[("7g7f", 4)])]);
        let unmatched = args_for_unmatched(dir.path(), &good);
        let error = run(&unmatched).err().unwrap();
        assert!(error.to_string().contains("正規表現"), "{error:#}");
    }

    fn args_for_unmatched(dir: &Path, game: &[u8]) -> Args {
        args(vec![write(dir, "0.hcpe3", &[game.to_vec()])], dir, 2)
    }

    #[test]
    fn json_keys_are_unique_and_empty_input_has_zero_rate() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = args(vec![write(dir.path(), "alpha.hcpe3", &[])], dir.path(), 2);
        args.source_pattern = None;
        let stats = run(&args).unwrap();
        assert_eq!((stats.counts.rows, stats.unique_positions, stats.duplicate_rate), (0, 0, 0.0));
        assert_eq!(stats.sources[0].source, args.inputs[0].to_string_lossy());

        let json = serde_json::to_string(&stats).unwrap();
        assert_eq!(json.matches("\"rows\":").count(), 2 + OCCURRENCE_BUCKETS.len() + PLY_BANDS);
        let top = &json[..json.find("\"occurrences\"").unwrap()];
        assert_eq!(top.matches("\"rows\":").count(), 1);
    }

    #[test]
    fn late_plies_share_the_last_band_and_illegal_played_moves_reject_the_game() {
        let dir = tempfile::tempdir().unwrap();
        let cycle = [
            ply("5i5h", 0, &[("5i5h", 1)]),
            ply("5a5b", 0, &[("5a5b", 1)]),
            ply("5h5i", 0, &[("5h5i", 1)]),
            ply("5b5a", 0, &[("5b5a", 1)]),
        ];
        let plies: Vec<PlySpec> = (0..20).map(|index| ply_copy(&cycle[index % 4])).collect();
        let long = game(0, &plies);
        let illegal = game(1, &[ply("7g7f", 0, &[("7g7f", 4)]), ply("7g7e", 0, &[])]);
        let input = write(dir.path(), "alpha.hcpe3", &[long, illegal]);
        let mut args = args(vec![input], dir.path(), 3);
        assert!(run(&args).is_err());

        args.skip_invalid_games = true;
        let stats = run(&args).unwrap();
        assert_eq!((stats.sources[0].games, stats.sources[0].rejected_games), (1, 1));
        // 4 手周期の 20 手なので、異なる局面は 4 つで各 5 回。手数帯は幅 1 で、15 手目以降の 5 行が最後の帯。
        assert_eq!((stats.counts.rows, stats.unique_positions), (20, 4));
        assert_eq!(stats.occurrences[3].positions, 4);
        assert_eq!(stats.ply_bands[14].counts.rows, 1);
        assert_eq!(stats.ply_bands[PLY_BANDS - 1].counts.rows, 5);
        assert_eq!(stats.outcome_conflict_positions, 0);
    }

    fn ply_copy<'a>(spec: &PlySpec<'a>) -> PlySpec<'a> {
        ply(spec.played, spec.eval, spec.visits)
    }

    #[test]
    fn subdivides_skewed_partitions_and_streams_a_single_repeated_key() {
        let dir = tempfile::tempdir().unwrap();
        let inputs = fixture(dir.path());
        let mut args = args(inputs.clone(), dir.path(), 1);
        args.conflict_rates = true;
        let expected = run(&args).unwrap();
        assert_eq!(expected.outcome_conflict_rate, Some(0.5));
        assert_eq!(expected.sources[0].within.as_ref().unwrap().outcome_conflict_positions, 0);
        let alpha = expected.sources[0].within.as_ref().unwrap();
        assert_eq!(alpha.occurrences, [0, 2, 0, 0, 0, 0, 0, 0]);
        assert_eq!(alpha.duplicated_position_eval_spread, [1, 1, 0, 0, 0, 0]);
        assert_eq!(alpha.best_move_conflict_rate, 0.5);
        let opening = expected.ply_bands[0].within.as_ref().unwrap();
        assert_eq!(opening.outcome_conflict_rate, 1.0);
        assert_eq!(opening.duplicated_position_eval_spread, [0, 0, 0, 1, 0, 0]);
        let mut stats = Stats::new(1);
        stats.within_groups = true;
        let mut partitions = Partitions::create(dir.path(), 1).unwrap();
        for path in inputs {
            let source = stats
                .source_index(&source_label(&path, args.source_pattern.as_ref()).unwrap())
                .unwrap();
            collect(
                File::open(path).unwrap(),
                "fixture",
                source,
                &args,
                &mut stats,
                &mut partitions,
            )
            .unwrap();
        }
        for mut writer in partitions.writers {
            writer.flush().unwrap();
        }
        summarize_file(&Partitions::path(partitions.dir.path(), 0), &mut stats, 1).unwrap();
        stats.finish();
        assert_eq!(serde_json::to_value(stats).unwrap(), serde_json::to_value(expected).unwrap());
    }

    #[test]
    fn row_round_trips_through_partition_bytes() {
        let row = Row {
            position: u128::MAX - 5,
            source: 513,
            band: 15,
            outcome: -1,
            best_move: 2186,
            eval: -30000,
        };
        assert_eq!(Row::from_bytes(&row.to_bytes()), row);
    }
}
