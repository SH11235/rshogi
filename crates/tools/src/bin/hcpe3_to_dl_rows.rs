use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use clap::{Args as ClapArgs, Parser, ValueEnum};
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_dl::{features::make_move_label, tokens::encode};
use rshogi_mcts::History;
use sha2::{Digest, Sha256};
use tools::hcpe3::{
    GameHeader, excluded_by_recent_repetition, find_legal_move, read_candidate, read_game_header,
    read_move_header, start_position,
};
use tools::packed_sfen::{hcpe_result_to_stm, move_to_hcpe_move16};

const HEADER: &[u8; 8] = b"RSDLHC01";
const VALUE_TARGET_HEADER: &[u8; 8] = b"RSDLHC02";
const AUXILIARY_HEADER: &[u8; 8] = b"RSDLHC03";
const AUXILIARY_VALUE_TARGET_HEADER: &[u8; 8] = b"RSDLHC04";
const NO_NEXT_MOVE: u16 = u16::MAX;
/// 補助の教師に書く終局理由フラグ。千日手 0x4、入玉宣言 0x8、最大手数 0x10。
const END_REASON_FLAGS: u8 = 0x1c;
const DEFAULT_EVAL_SCALE: f64 = 0.0013226;
const MAX_LEGAL_MOVES: usize = 593;

#[derive(Parser)]
#[command(about = "HCPE3 を再生し、訪問数付きの学習行を標準出力へ書く")]
struct Args {
    /// HCPE3 ファイル。入力順を維持し、- は標準入力を表す。
    #[arg(required = true, value_name = "HCPE3")]
    inputs: Vec<PathBuf>,
    /// 非合法な実着手・候補手、または重複候補を含む対局を除外する。
    #[arg(long)]
    skip_invalid_games: bool,
    #[command(flatten)]
    filters: Filters,
    /// 勝敗と混ぜる局面評価の重み（0.0〜1.0）。
    #[arg(long, default_value_t = 0.0)]
    value_eval_weight: f64,
    /// 評価値を勝率に換算する sigmoid の係数。
    #[arg(long, default_value_t = DEFAULT_EVAL_SCALE)]
    value_eval_scale: f64,
    /// 各行に、相手の次の手のラベル・終局までの手数・終局理由フラグを足す。
    #[arg(long)]
    auxiliary_targets: bool,
    /// 出力する対局のうち先頭の N 局を、検査だけして書かずに読み飛ばす。
    #[arg(long, default_value_t = 0, value_name = "N")]
    skip_games: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Repetition {
    Recent16,
    Full,
}

#[derive(ClapArgs, Default, PartialEq, Eq)]
struct Filters {
    /// 反復に入る実着手の行を除外する。開始局面以後の履歴だけを使う。
    #[arg(long, value_enum)]
    exclude_repetition: Option<Repetition>,
    /// 通常の勝敗で終わった対局の末尾に連続する詰み評価の行を除外する。
    #[arg(long)]
    exclude_mate_tail: bool,
    /// 最大手数の終局フラグがある対局を丸ごと除外する。
    #[arg(long)]
    exclude_max_move_games: bool,
}

#[derive(Clone, Copy)]
struct ValueMix {
    weight: f64,
    scale: f64,
}

/// 行の価値の列の形と、補助の教師の列を足すか。
#[derive(Clone, Copy, Default)]
struct RowFormat {
    value_mix: Option<ValueMix>,
    auxiliary: bool,
}

impl RowFormat {
    fn header(self) -> &'static [u8; 8] {
        match (self.auxiliary, self.value_mix.is_some()) {
            (false, false) => HEADER,
            (false, true) => VALUE_TARGET_HEADER,
            (true, false) => AUXILIARY_HEADER,
            (true, true) => AUXILIARY_VALUE_TARGET_HEADER,
        }
    }
}

impl ValueMix {
    fn target(self, result: i8, eval: i16) -> f32 {
        let outcome = f64::from(result + 1) * 0.5;
        let estimate = 1.0 / (1.0 + (-f64::from(eval) * self.scale).exp());
        ((1.0 - self.weight) * outcome + self.weight * estimate) as f32
    }
}

#[derive(Debug)]
struct InvalidGame(String);

impl std::fmt::Display for InvalidGame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidGame {}

struct Ply {
    selected: u16,
    eval: i16,
    visits: Vec<(u16, u16)>,
}

struct Game {
    header: GameHeader,
    key: [u8; 32],
    plies: Vec<Ply>,
}

fn read_game(reader: &mut impl Read) -> Result<Option<Game>> {
    let Some(header) = read_game_header(reader)? else {
        return Ok(None);
    };
    let mut key = Sha256::new();
    key.update(header.hcp);
    let mut plies = Vec::with_capacity(usize::from(header.move_count));
    for _ in 0..header.move_count {
        let record = read_move_header(reader)?;
        ensure!(
            usize::from(record.candidate_count) <= MAX_LEGAL_MOVES,
            "候補手数が合法手数の上限を超えています"
        );
        key.update(record.move16.to_le_bytes());
        let mut visits = Vec::with_capacity(usize::from(record.candidate_count));
        for _ in 0..record.candidate_count {
            let (candidate, count) = read_candidate(reader)?;
            if count != 0 {
                visits.push((candidate, count));
            }
        }
        plies.push(Ply {
            selected: record.move16,
            eval: record.eval,
            visits,
        });
    }
    Ok(Some(Game {
        header,
        key: key.finalize().into(),
        plies,
    }))
}

fn write_game(
    output: &mut impl Write,
    game: &Game,
    format: RowFormat,
    excluded: Option<&[bool]>,
) -> Result<u64> {
    let mut position = start_position(&game.header.hcp)?;
    position.try_reserve_move_history(game.plies.len())?;
    let rows = u16::try_from(
        game.plies
            .iter()
            .enumerate()
            .filter(|(i, ply)| !ply.visits.is_empty() && excluded.is_none_or(|mask| !mask[*i]))
            .count(),
    )?;
    output.write_all(&game.key)?;
    output.write_all(&game.header.move_count.to_le_bytes())?;
    output.write_all(&rows.to_le_bytes())?;

    let mut legal_moves = MoveList::new();
    let mut labels = Vec::with_capacity(MAX_LEGAL_MOVES);
    let mut candidates = Vec::with_capacity(MAX_LEGAL_MOVES);
    // 相手の次の手のラベルは次の手を合法手と照合してから決まるので、直前の行を 1 行だけ持つ。
    let mut pending = Vec::new();
    let mut next_move_offset = None;
    for (number, ply) in game.plies.iter().enumerate() {
        legal_moves.set_len(0);
        generate_legal_all(&position, &mut legal_moves);
        let selected = legal_moves
            .iter()
            .copied()
            .find(|&candidate| move_to_hcpe_move16(candidate) == ply.selected)
            .ok_or_else(|| InvalidGame(format!("{} 手目の実着手が非合法です", number + 1)))?;
        let side = position.side_to_move();
        if let Some(offset) = next_move_offset.take() {
            let label = u16::try_from(make_move_label(selected, side))?;
            pending[offset..offset + 2].copy_from_slice(&label.to_le_bytes());
            output.write_all(&pending)?;
        }
        if !ply.visits.is_empty() {
            labels.clear();
            for &legal in &legal_moves {
                labels.push((
                    move_to_hcpe_move16(legal),
                    u16::try_from(make_move_label(legal, side))?,
                ));
            }
            candidates.clear();
            for &(requested, visits) in &ply.visits {
                let label = labels
                    .iter()
                    .find_map(|&(code, label)| (code == requested).then_some(label))
                    .ok_or_else(|| {
                        InvalidGame(format!("{} 手目の候補手が非合法です", number + 1))
                    })?;
                ensure!(
                    !candidates.iter().any(|&(previous, _)| previous == label),
                    InvalidGame(format!("{} 手目の候補手が重複しています", number + 1))
                );
                candidates.push((label, visits));
            }
            if excluded.is_none_or(|mask| !mask[number]) {
                let score =
                    hcpe_result_to_stm(game.header.result, side).context("不正な手番基準の勝敗")?;
                pending.clear();
                pending.extend_from_slice(&u16::try_from(number)?.to_le_bytes());
                pending.extend_from_slice(&encode(&position)?);
                pending.extend_from_slice(
                    &u16::try_from(make_move_label(selected, side))?.to_le_bytes(),
                );
                pending.extend_from_slice(&u16::try_from(labels.len())?.to_le_bytes());
                pending.extend_from_slice(&u16::try_from(candidates.len())?.to_le_bytes());
                if let Some(mix) = format.value_mix {
                    pending.extend_from_slice(&mix.target(score, ply.eval).to_le_bytes());
                } else {
                    pending.push(u8::try_from(score + 1)?);
                }
                if format.auxiliary {
                    next_move_offset = Some(pending.len());
                    pending.extend_from_slice(&NO_NEXT_MOVE.to_le_bytes());
                    let moves_left = game.header.move_count - u16::try_from(number)?;
                    pending.extend_from_slice(&moves_left.to_le_bytes());
                    pending.push(game.header.end_flags & END_REASON_FLAGS);
                }
                for &(_, label) in &labels {
                    pending.extend_from_slice(&label.to_le_bytes());
                }
                for &(label, visits) in &candidates {
                    pending.extend_from_slice(&label.to_le_bytes());
                    pending.extend_from_slice(&visits.to_le_bytes());
                }
                if !format.auxiliary {
                    output.write_all(&pending)?;
                }
            }
        }
        let gives_check = position.gives_check(selected);
        position.do_move(selected, gives_check);
    }
    if next_move_offset.is_some() {
        output.write_all(&pending)?;
    }
    Ok(u64::from(rows))
}

fn convert(
    mut input: impl Read,
    output: &mut impl Write,
    name: &str,
    format: RowFormat,
) -> Result<(u64, u64)> {
    let mut games = 0u64;
    let mut rows = 0u64;
    let mut frame = Vec::new();
    loop {
        let context = || format!("{name} の対局 {}", games + 1);
        let Some(game) = read_game(&mut input).with_context(context)? else {
            return Ok((games, rows));
        };
        frame.clear();
        rows += write_game(&mut frame, &game, format, None).with_context(context)?;
        output.write_all(&frame)?;
        games += 1;
    }
}

fn convert_skipping(
    mut input: impl Read,
    output: &mut impl Write,
    name: &str,
    format: RowFormat,
) -> Result<(u64, u64)> {
    let mut frame = Vec::new();
    let mut number = 1u64;
    let mut rejected = 0u64;
    let mut rows = 0u64;
    loop {
        let context = || format!("{name} の対局 {number}");
        let Some(game) = read_game(&mut input).with_context(context)? else {
            break;
        };
        frame.clear();
        match write_game(&mut frame, &game, format, None) {
            Ok(count) => {
                output.write_all(&frame)?;
                rows += count;
            }
            Err(error) if error.is::<InvalidGame>() => {
                eprintln!("{}: {error}", context());
                rejected += 1;
            }
            Err(error) => return Err(error).with_context(context),
        }
        number += 1;
    }
    eprintln!("rejected_games={rejected}");
    Ok((number - 1 - rejected, rows))
}

fn exclusion_mask(game: &Game, filters: &Filters) -> Result<Vec<bool>> {
    let mut mask = vec![false; game.plies.len()];
    if filters.exclude_mate_tail && game.header.result != 0 && game.header.end_flags & 0x1c == 0 {
        let end = game
            .plies
            .iter()
            .rposition(|ply| ply.eval.unsigned_abs() < 30000)
            .map_or(0, |index| index + 1);
        mask[end..].fill(true);
    }
    let Some(mode) = filters.exclude_repetition else {
        return Ok(mask);
    };
    let mut pos = start_position(&game.header.hcp)?;
    pos.try_reserve_move_history(game.plies.len())?;
    let mut full = (mode == Repetition::Full).then(|| History::new(&pos));
    let mut legal = MoveList::new();
    for (i, ply) in game.plies.iter().enumerate() {
        legal.set_len(0);
        generate_legal_all(&pos, &mut legal);
        let selected = find_legal_move(&legal, ply.selected)
            .ok_or_else(|| InvalidGame(format!("{} 手目の実着手が非合法です", i + 1)))?;
        pos.do_move(selected, pos.gives_check(selected));
        mask[i] |= if let Some(history) = &mut full {
            history.push(&pos);
            history.outcome().is_some()
        } else {
            excluded_by_recent_repetition(&pos)
        };
    }
    Ok(mask)
}

fn convert_filtered(
    mut input: impl Read,
    output: &mut impl Write,
    name: &str,
    skip: bool,
    format: RowFormat,
    filters: &Filters,
) -> Result<(u64, u64)> {
    let (mut number, mut games, mut rows, mut omitted, mut rejected) = (1u64, 0, 0, 0, 0);
    let mut frame = Vec::new();
    loop {
        let context = || format!("{name} の対局 {number}");
        let Some(game) = read_game(&mut input).with_context(context)? else {
            break;
        };
        let total = game.plies.iter().filter(|p| !p.visits.is_empty()).count() as u64;
        let drop_game = filters.exclude_max_move_games && game.header.end_flags & 0x10 != 0;
        frame.clear();
        let result = if drop_game {
            write_game(&mut io::sink(), &game, format, None).map(|_| 0)
        } else {
            exclusion_mask(&game, filters)
                .and_then(|mask| write_game(&mut frame, &game, format, Some(&mask)))
        };
        match result {
            Ok(n) => {
                output.write_all(&frame)?;
                games += u64::from(!drop_game);
                rows += n;
                omitted += total - n;
            }
            Err(error) if skip && error.is::<InvalidGame>() => {
                eprintln!("{}: {error}", context());
                rejected += 1;
            }
            Err(error) => return Err(error).with_context(context),
        }
        number += 1;
    }
    if skip {
        eprintln!("rejected_games={rejected}");
    }
    eprintln!("excluded_rows={omitted}");
    Ok((games, rows))
}

/// 先頭の `remaining` 局の出力を捨てる。各 convert 関数が 1 局の出力を 1 回の
/// `write_all` で書き、除外した対局では何も書かないことを前提に、空でない書き込みを 1 局と数える。
struct SkipGames<'a, W: Write> {
    inner: &'a mut W,
    remaining: u64,
}

impl<W: Write> Write for SkipGames<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.remaining > 0 && !buf.is_empty() {
            self.remaining -= 1;
        } else {
            self.inner.write_all(buf)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn convert_input(
    input: impl Read,
    output: &mut impl Write,
    name: &str,
    skip: bool,
    format: RowFormat,
    filters: &Filters,
) -> Result<(u64, u64)> {
    if *filters != Filters::default() {
        convert_filtered(input, output, name, skip, format, filters)
    } else if skip {
        convert_skipping(input, output, name, format)
    } else {
        convert(input, output, name, format)
    }
}

fn main() -> Result<()> {
    let args = Args::parse();
    ensure!(
        args.inputs.iter().filter(|path| path.as_os_str() == "-").count() <= 1,
        "標準入力は一度だけ指定できます"
    );
    ensure!((0.0..=1.0).contains(&args.value_eval_weight), "局面評価の重みは 0.0〜1.0");
    ensure!(
        args.value_eval_scale.is_finite() && args.value_eval_scale > 0.0,
        "勝率換算係数は正の有限値"
    );
    let format = RowFormat {
        value_mix: (args.value_eval_weight > 0.0).then_some(ValueMix {
            weight: args.value_eval_weight,
            scale: args.value_eval_scale,
        }),
        auxiliary: args.auxiliary_targets,
    };
    let mut stdout = BufWriter::new(io::stdout().lock());
    stdout.write_all(format.header())?;
    let mut output = SkipGames {
        inner: &mut stdout,
        remaining: args.skip_games,
    };
    for input in &args.inputs {
        let name = input.to_string_lossy();
        let (games, rows) = if input.as_os_str() == "-" {
            convert_input(
                io::stdin().lock(),
                &mut output,
                &name,
                args.skip_invalid_games,
                format,
                &args.filters,
            )?
        } else {
            let file = File::open(input).with_context(|| format!("{name} を開けません"))?;
            convert_input(
                BufReader::new(file),
                &mut output,
                &name,
                args.skip_invalid_games,
                format,
                &args.filters,
            )?
        };
        eprintln!("{name} {games} games, {rows} policy rows");
    }
    ensure!(output.remaining == 0, "読み飛ばす対局数が入力の対局数を超えています");
    output.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use rshogi_core::position::Position;
    use rshogi_core::types::{Color, Move};
    use rshogi_dl::tokens::TOKEN_COUNT as TOKEN_BYTES;
    use tools::packed_sfen::pack_position_hcp;

    fn move_code(usi: &str) -> u16 {
        move_to_hcpe_move16(Move::from_usi(usi).unwrap())
    }

    fn game(moves: &[(&str, &[(&str, u16)])]) -> Vec<u8> {
        let mut position = Position::new();
        position.set_hirate();
        let mut bytes = pack_position_hcp(&position).to_vec();
        bytes.extend_from_slice(&u16::try_from(moves.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(&[2 | 8, 0]);
        for &(played, visits) in moves {
            bytes.extend_from_slice(&move_code(played).to_le_bytes());
            bytes.extend_from_slice(&0i16.to_le_bytes());
            bytes.extend_from_slice(&u16::try_from(visits.len()).unwrap().to_le_bytes());
            for &(candidate, count) in visits {
                bytes.extend_from_slice(&move_code(candidate).to_le_bytes());
                bytes.extend_from_slice(&count.to_le_bytes());
            }
        }
        bytes
    }

    #[test]
    fn replays_zero_visit_moves_and_preserves_selected_and_searched_labels() {
        let raw = game(&[
            ("7g7f", &[("7g7f", 0)]),
            ("3c3d", &[("8c8d", 30), ("3c3d", 0)]),
        ]);
        let mut output = Vec::new();
        assert_eq!(
            convert(Cursor::new(&raw), &mut output, "input", RowFormat::default()).unwrap(),
            (1, 1)
        );

        let mut hash = Sha256::new();
        hash.update(&raw[..32]);
        hash.update(move_code("7g7f").to_le_bytes());
        hash.update(move_code("3c3d").to_le_bytes());
        assert_eq!(&output[..32], &hash.finalize()[..]);
        assert_eq!(&output[32..38], &[2, 0, 1, 0, 1, 0]);

        let mut position = Position::new();
        position.set_hirate();
        let first = position.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
        position.do_move(first, position.gives_check(first));
        assert_eq!(&output[38..134], &encode(&position).unwrap());
        let label = |usi| -> [u8; 2] {
            let mv = position.to_move(Move::from_usi(usi).unwrap()).unwrap();
            u16::try_from(make_move_label(mv, position.side_to_move()))
                .unwrap()
                .to_le_bytes()
        };
        assert_eq!(&output[134..136], &label("3c3d"));
        assert_eq!(&output[138..141], &[1, 0, 2]);
        let legal_count = usize::from(u16::from_le_bytes(output[136..138].try_into().unwrap()));
        let visit_start = 141 + 2 * legal_count;
        assert_eq!(&output[visit_start..visit_start + 2], &label("8c8d"));
        assert_eq!(&output[visit_start + 2..], &[30, 0]);
    }

    /// 補助列つきの行から (手数番号, 相手の次の手, 終局までの手数, 終局理由) を順に取り出す。
    fn auxiliary_rows(frame: &[u8], value_bytes: usize) -> Vec<(u16, u16, u16, u8)> {
        let read = |at: usize| u16::from_le_bytes(frame[at..at + 2].try_into().unwrap());
        let mut rows = Vec::new();
        let mut cursor = 36;
        for _ in 0..read(34) {
            let fixed = cursor + 2 + TOKEN_BYTES + 6 + value_bytes;
            let (legal, visits) =
                (read(cursor + 2 + TOKEN_BYTES + 2), read(cursor + 2 + TOKEN_BYTES + 4));
            rows.push((read(cursor), read(fixed), read(fixed + 2), frame[fixed + 4]));
            cursor = fixed + 5 + 2 * usize::from(legal) + 4 * usize::from(visits);
        }
        assert_eq!(cursor, frame.len());
        rows
    }

    #[test]
    fn auxiliary_targets_label_the_next_move_from_the_movers_side() {
        let moves = ["7g7f", "3c3d", "8i7g", "2a3c", "2g2f"];
        let visits: Vec<&[(&str, u16)]> = vec![
            &[("7g7f", 3)],
            &[],
            &[("8i7g", 1)],
            &[("2a3c", 2)],
            &[("2g2f", 1)],
        ];
        let raw = game(&moves.iter().copied().zip(visits).collect::<Vec<_>>());
        let mut position = Position::new();
        position.set_hirate();
        let mut labels = Vec::new();
        for usi in moves {
            let mv = position.to_move(Move::from_usi(usi).unwrap()).unwrap();
            labels.push(u16::try_from(make_move_label(mv, position.side_to_move())).unwrap());
            position.do_move(mv, position.gives_check(mv));
        }
        let white_knight = Move::from_usi("2a3c").unwrap();
        assert_ne!(labels[3], u16::try_from(make_move_label(white_knight, Color::Black)).unwrap());

        let mut plain = Vec::new();
        convert(Cursor::new(&raw), &mut plain, "input", RowFormat::default()).unwrap();
        let format = RowFormat {
            value_mix: None,
            auxiliary: true,
        };
        let mut output = Vec::new();
        assert_eq!(convert(Cursor::new(&raw), &mut output, "input", format).unwrap(), (1, 4));
        assert_eq!(
            auxiliary_rows(&output, 1),
            [
                (0, labels[1], 5, 8),
                (2, labels[3], 3, 8),
                (3, labels[4], 2, 8),
                (4, NO_NEXT_MOVE, 1, 8),
            ]
        );
        assert_eq!(output.len(), plain.len() + 4 * 5);
        assert_eq!(output[..36], plain[..36]);

        let filters = Filters {
            exclude_mate_tail: true,
            ..Filters::default()
        };
        let mut tail = raw.clone();
        tail[34] = 1;
        let last_eval = tail.len() - 4 - 4;
        tail[last_eval..last_eval + 2].copy_from_slice(&30_000i16.to_le_bytes());
        let mut filtered = Vec::new();
        convert_filtered(&tail[..], &mut filtered, "input", false, format, &filters).unwrap();
        assert_eq!(
            auxiliary_rows(&filtered, 1),
            [
                (0, labels[1], 5, 0),
                (2, labels[3], 3, 0),
                (3, labels[4], 2, 0)
            ]
        );

        let mixed = RowFormat {
            value_mix: Some(ValueMix {
                weight: 0.5,
                scale: DEFAULT_EVAL_SCALE,
            }),
            auxiliary: true,
        };
        let mut output = Vec::new();
        convert(Cursor::new(&raw), &mut output, "input", mixed).unwrap();
        assert_eq!(auxiliary_rows(&output, 4)[0], (0, labels[1], 5, 8));
        assert_eq!(mixed.header(), b"RSDLHC04");
        assert_eq!(format.header(), b"RSDLHC03");
    }

    #[test]
    fn auxiliary_targets_cover_promotions_drops_and_keep_only_end_reason_flags() {
        let moves = [
            "7g7f", "3c3d", "8i7g", "2a3c", "7g6e", "3c4e", "6e7c+", "4e3g+", "8h2b+", "3a2b",
            "B*5e", "B*6f", "6g6f",
        ];
        let visits: Vec<Vec<(&str, u16)>> = moves.iter().map(|&m| vec![(m, 1)]).collect();
        let mut raw =
            game(&moves.iter().zip(&visits).map(|(&m, v)| (m, v.as_slice())).collect::<Vec<_>>());
        raw[34] = 2 | 0x08 | 0x20 | 0x40;
        let mut position = Position::new();
        position.set_hirate();
        let mut labels = Vec::new();
        for usi in moves {
            let mv = position.to_move(Move::from_usi(usi).unwrap()).unwrap();
            labels.push(u16::try_from(make_move_label(mv, position.side_to_move())).unwrap());
            position.do_move(mv, position.gives_check(mv));
        }
        let format = RowFormat {
            value_mix: None,
            auxiliary: true,
        };
        let mut output = Vec::new();
        convert(Cursor::new(&raw), &mut output, "input", format).unwrap();
        let count = u16::try_from(moves.len()).unwrap();
        let expected: Vec<_> = (0..count)
            .map(|i| {
                let next = labels.get(usize::from(i) + 1).copied().unwrap_or(NO_NEXT_MOVE);
                (i, next, count - i, 0x08)
            })
            .collect();
        assert_eq!(auxiliary_rows(&output, 1), expected);
    }

    #[test]
    fn mixes_outcome_and_signed_evaluation() {
        let mut raw = game(&[("7g7f", &[("7g7f", 4)])]);
        raw[38..40].copy_from_slice(&512i16.to_le_bytes());
        let mut output = Vec::new();
        let mix = ValueMix {
            weight: 0.333,
            scale: DEFAULT_EVAL_SCALE,
        };
        convert(
            Cursor::new(raw),
            &mut output,
            "input",
            RowFormat {
                value_mix: Some(mix),
                auxiliary: false,
            },
        )
        .unwrap();
        let encoded = f32::from_le_bytes(output[140..144].try_into().unwrap());
        let estimate = (1.0 / (1.0 + (-512.0 * DEFAULT_EVAL_SCALE).exp())) as f32;
        assert!((encoded - 0.333 * estimate).abs() < 1e-6);
        assert_eq!(ValueMix { weight: 0.0, ..mix }.target(1, -512), 1.0);
        assert!((ValueMix { weight: 1.0, ..mix }.target(-1, -512) - (1.0 - estimate)).abs() < 1e-6);
    }

    #[test]
    fn rejects_truncation_and_invalid_positive_candidates() {
        let mut truncated = game(&[("7g7f", &[("7g7f", 4)])]);
        truncated.pop();
        let illegal = game(&[("7g7f", &[("7g7e", 4)])]);
        let duplicated = game(&[("7g7f", &[("7g7f", 4), ("7g7f", 2)])]);
        for input in [truncated, illegal, duplicated] {
            let error = convert(Cursor::new(input), &mut Vec::new(), "input", RowFormat::default())
                .unwrap_err();
            assert!(error.to_string().contains("対局 1"), "{error:#}");
        }
    }

    #[test]
    fn skips_entire_invalid_game_and_still_rejects_truncated_input() {
        let good = game(&[("7g7f", &[("7g7f", 4)])]);
        let bad = game(&[("7g7f", &[("7g7f", 4)]), ("7g7e", &[])]);
        let mut expected = Vec::new();
        convert(Cursor::new(&good), &mut expected, "input", RowFormat::default()).unwrap();
        let mut actual = Vec::new();
        let combined = [bad, good.clone()].concat();
        assert_eq!(
            convert_skipping(Cursor::new(combined), &mut actual, "input", RowFormat::default())
                .unwrap(),
            (1, 1)
        );
        assert_eq!(actual, expected);
        assert!(
            convert_skipping(
                Cursor::new(&good[..good.len() - 1]),
                &mut Vec::new(),
                "input",
                RowFormat::default()
            )
            .is_err()
        );
    }

    #[test]
    fn skip_games_drops_only_the_first_emitted_games() {
        let first = game(&[("7g7f", &[("7g7f", 4)])]);
        let invalid = game(&[("7g7f", &[("7g7f", 4)]), ("7g7e", &[])]);
        let second = game(&[("2g2f", &[("2g2f", 3)])]);
        let third = game(&[("5g5f", &[("5g5f", 2)]), ("3c3d", &[("3c3d", 1)])]);
        let combined = [first, invalid, second.clone(), third.clone()].concat();
        let filters = Filters {
            exclude_mate_tail: true,
            ..Filters::default()
        };
        for filters in [Filters::default(), filters] {
            let mut expected = Vec::new();
            convert_input(
                &[second.clone(), third.clone()].concat()[..],
                &mut expected,
                "input",
                true,
                RowFormat::default(),
                &filters,
            )
            .unwrap();
            let mut actual = Vec::new();
            let mut output = SkipGames {
                inner: &mut actual,
                remaining: 1,
            };
            convert_input(
                &combined[..],
                &mut output,
                "input",
                true,
                RowFormat::default(),
                &filters,
            )
            .unwrap();
            assert_eq!(output.remaining, 0);
            assert_eq!(actual, expected);
        }
        // 学習行の無い対局も対局フレームは出るので、1 局と数える。
        let without_rows = game(&[("7g7f", &[])]);
        let mut actual = Vec::new();
        let mut output = SkipGames {
            inner: &mut actual,
            remaining: 2,
        };
        convert(
            Cursor::new([without_rows, second, third.clone()].concat()),
            &mut output,
            "input",
            RowFormat::default(),
        )
        .unwrap();
        let mut expected = Vec::new();
        convert(Cursor::new(third), &mut expected, "input", RowFormat::default()).unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn repetition_starts_at_hcp_and_keeps_original_row_numbers_and_positions() {
        let cycle = ["5i5h", "5a5b", "5h5i", "5b5a"];
        let moves: Vec<_> = cycle.iter().cycle().take(12).copied().chain(["7g7f"]).collect();
        let visits: Vec<_> = moves.iter().map(|&m| [(m, 1)]).collect();
        let raw =
            game(&moves.iter().zip(&visits).map(|(&m, v)| (m, v.as_slice())).collect::<Vec<_>>());
        let game = read_game(&mut &raw[..]).unwrap().unwrap();
        let start = start_position(&game.header.hcp).unwrap();
        assert_eq!(start.game_ply(), 1);
        for (mode, removed) in [
            (Repetition::Recent16, (3..12).collect::<Vec<_>>()),
            (Repetition::Full, vec![11]),
        ] {
            let filters = Filters {
                exclude_repetition: Some(mode),
                ..Filters::default()
            };
            let mask = exclusion_mask(&game, &filters).unwrap();
            assert_eq!(
                mask.iter().enumerate().filter_map(|(i, &x)| x.then_some(i)).collect::<Vec<_>>(),
                removed
            );
            let mut bytes = Vec::new();
            let n = convert_filtered(
                &raw[..],
                &mut bytes,
                "fixture",
                false,
                RowFormat::default(),
                &filters,
            )
            .unwrap()
            .1;
            assert_eq!(n, 13 - removed.len() as u64);
            assert_eq!(u16::from_le_bytes(bytes[34..36].try_into().unwrap()) as u64, n);
            let mut cursor = 36;
            let mut pos = start_position(&game.header.hcp).unwrap();
            for (i, &m) in moves.iter().enumerate() {
                if !removed.contains(&i) {
                    assert_eq!(&bytes[cursor..cursor + 2], &(i as u16).to_le_bytes());
                    assert_eq!(&bytes[cursor + 2..cursor + 98], &encode(&pos).unwrap());
                    let legal =
                        u16::from_le_bytes(bytes[cursor + 100..cursor + 102].try_into().unwrap());
                    cursor += 105 + 2 * usize::from(legal) + 4;
                }
                let mv = pos.to_move(Move::from_usi(m).unwrap()).unwrap();
                pos.do_move(mv, pos.gives_check(mv));
            }
            assert_eq!(cursor, bytes.len());
        }
    }

    #[test]
    fn maximum_move_flag_drops_game_and_mate_scores_only_trim_normal_win_tail() {
        let mut raw = game(&[("7g7f", &[("7g7f", 1)]), ("3c3d", &[("3c3d", 1)])]);
        raw[34] = 1;
        raw[48..50].copy_from_slice(&i16::MIN.to_le_bytes());
        let filters = Filters {
            exclude_mate_tail: true,
            exclude_max_move_games: true,
            ..Filters::default()
        };
        let run = |raw: &[u8]| {
            convert_filtered(raw, &mut Vec::new(), "input", false, RowFormat::default(), &filters)
                .unwrap()
        };
        assert_eq!(run(&raw), (1, 1));
        raw[34] = 0;
        assert_eq!(run(&raw), (1, 2));
        raw[34] = 1 | 8;
        assert_eq!(run(&raw), (1, 2));
        raw[34] = 0x10;
        assert_eq!(run(&raw), (0, 0));
    }

    #[test]
    fn mate_tail_stops_at_a_finite_move_without_a_training_row() {
        let mut raw = game(&[
            ("7g7f", &[("7g7f", 1)]),
            ("3c3d", &[]),
            ("2g2f", &[("2g2f", 1)]),
        ]);
        raw[34] = 1;
        raw[38..40].copy_from_slice(&30_000i16.to_le_bytes());
        raw[54..56].copy_from_slice(&(-30_000i16).to_le_bytes());
        let filters = Filters {
            exclude_mate_tail: true,
            ..Filters::default()
        };
        let game = read_game(&mut &raw[..]).unwrap().unwrap();
        assert_eq!(exclusion_mask(&game, &filters).unwrap(), [false, false, true]);
    }

    #[test]
    fn skips_whole_invalid_game_when_filtering_rows() {
        let mut good = game(&[("7g7f", &[("7g7f", 4)]), ("3c3d", &[("3c3d", 1)])]);
        good[34] = 1;
        good[48..50].copy_from_slice(&30_000i16.to_le_bytes());
        let mut bad = good.clone();
        bad[46..48].copy_from_slice(&move_code("7g7e").to_le_bytes());
        let filters = Filters {
            exclude_mate_tail: true,
            ..Filters::default()
        };
        let mut expected = Vec::new();
        assert_eq!(
            convert_input(&good[..], &mut expected, "input", false, RowFormat::default(), &filters)
                .unwrap(),
            (1, 1)
        );
        let raw = [bad, good].concat();
        let mut actual = Vec::new();
        assert_eq!(
            convert_input(&raw[..], &mut actual, "input", true, RowFormat::default(), &filters)
                .unwrap(),
            (1, 1)
        );
        assert_eq!(actual, expected);
    }

    #[test]
    fn hcp_discards_absolute_ply_and_perpetual_check_before_the_record() {
        let mut original = Position::new();
        original.set_sfen("4k4/9/5R3/9/9/9/9/9/4K4 b R2B4G4S4N4L18P 75").unwrap();
        let cycle = ["4c5c", "5a4a", "5c4c", "4a5a"];
        let mut before = History::new(&original);
        for m in cycle.iter().cycle().take(8) {
            let mv = original.to_move(Move::from_usi(m).unwrap()).unwrap();
            original.do_move(mv, original.gives_check(mv));
            before.push(&original);
        }
        assert_eq!(original.game_ply(), 83);
        assert!(original.state().continuous_check.iter().any(|&n| n >= 8));
        let visits: Vec<_> = cycle.iter().cycle().take(12).map(|&m| [(m, 1)]).collect();
        let moves: Vec<_> = visits.iter().map(|v| (v[0].0, v.as_slice())).collect();
        let mut raw = game(&moves);
        raw[..32].copy_from_slice(&pack_position_hcp(&original));
        let game = read_game(&mut &raw[..]).unwrap().unwrap();
        let start = start_position(&game.header.hcp).unwrap();
        assert_eq!(start.game_ply(), 1);
        assert_eq!(start.state().continuous_check, [0, 0]);
        for m in cycle {
            let mv = original.to_move(Move::from_usi(m).unwrap()).unwrap();
            original.do_move(mv, original.gives_check(mv));
            before.push(&original);
        }
        assert!(before.outcome().is_some());
        for mode in [Repetition::Recent16, Repetition::Full] {
            let filters = Filters {
                exclude_repetition: Some(mode),
                ..Filters::default()
            };
            let mask = exclusion_mask(&game, &filters).unwrap();
            assert!(mask[..11].iter().all(|&excluded| !excluded));
            assert_eq!(mask[11], mode == Repetition::Full);
            let mut frame = Vec::new();
            let (_, count) = convert_filtered(
                &raw[..],
                &mut frame,
                "fixture",
                false,
                RowFormat::default(),
                &filters,
            )
            .unwrap();
            assert_eq!(count, if mode == Repetition::Full { 11 } else { 12 });
        }
    }

    #[test]
    fn default_rejection_preserves_input_context_and_error_messages() {
        let mut invalid_result = game(&[]);
        invalid_result[34] = 0x13;
        for (raw, reason) in [
            (invalid_result, "不正な勝敗値: result=0x13"),
            (game(&[("7g7e", &[])]), "1 手目の実着手が非合法です"),
            (game(&[("7g7f", &[("7g7e", 1)])]), "1 手目の候補手が非合法です"),
            (game(&[("7g7f", &[("7g7f", 1), ("7g7f", 2)])]), "1 手目の候補手が重複しています"),
        ] {
            let error = convert_input(
                &raw[..],
                &mut Vec::new(),
                "fixture",
                false,
                RowFormat::default(),
                &Filters::default(),
            )
            .unwrap_err();
            assert_eq!(format!("{error:#}"), format!("fixture の対局 1: {reason}"));
        }
    }

    #[test]
    fn default_cli_preserves_complete_outcome_and_mixed_value_frames() {
        let raw = game(&[
            ("7g7f", &[("2g2f", 1), ("7g7f", 2)]),
            ("3c3d", &[("3c3d", 5)]),
        ]);
        for (options, expected) in [
            (
                vec!["convert", "-"],
                "dbd3999b10a706b52d17cc2ac9e82741e4fd6db67f2f5c7c947fbbc3f32c83ef",
            ),
            (
                vec!["convert", "--value-eval-weight", "0.333", "-"],
                "2361cbc40a9f32cef76f2510250fa38be0189f18127bccd274726211bd6c6f9f",
            ),
        ] {
            let args = Args::parse_from(options);
            let format = RowFormat {
                value_mix: (args.value_eval_weight > 0.0).then_some(ValueMix {
                    weight: args.value_eval_weight,
                    scale: args.value_eval_scale,
                }),
                auxiliary: args.auxiliary_targets,
            };
            let mut frame = format.header().to_vec();
            convert_input(
                &raw[..],
                &mut frame,
                "fixture",
                args.skip_invalid_games,
                format,
                &args.filters,
            )
            .unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&frame)), expected);
        }
    }
}
