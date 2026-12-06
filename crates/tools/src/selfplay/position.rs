use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use rshogi_core::movegen::{MoveList, generate_legal_allowing_missing_kings};
use rshogi_core::position::{Position, SFEN_HIRATE};
use rshogi_core::types::Move;

/// USI position 行を分解した結果。
pub struct ParsedPosition {
    pub startpos: bool,
    pub sfen: Option<String>,
    pub moves: Vec<String>,
    /// `--startpos-file` 内の元行番号。ファイル由来でない場合は None。
    pub source_line: Option<usize>,
}

/// 開始局面群をファイル / 単一SFEN / デフォルト(平手) からロードする。
pub fn load_start_positions(
    file: Option<&Path>,
    sfen: Option<&str>,
    pass_rights_black: Option<u8>,
    pass_rights_white: Option<u8>,
) -> Result<(Vec<ParsedPosition>, Vec<String>)> {
    match (file, sfen) {
        (Some(_), Some(_)) => {
            bail!("--startpos-file and --sfen cannot be used together");
        }
        (Some(path), None) => {
            let file = std::fs::File::open(path)
                .with_context(|| format!("failed to open {}", path.display()))?;
            let reader = BufReader::new(file);
            let mut positions = Vec::new();
            let mut commands = Vec::new();
            for (idx, line) in reader.lines().enumerate() {
                let line = line?;
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                // position形式または生のSFEN形式の両方をサポート
                let mut parsed = parse_position_line(trimmed)
                    .or_else(|_| parse_sfen_only(trimmed))
                    .with_context(|| {
                        format!("invalid position syntax on line {}: {}", idx + 1, trimmed)
                    })?;
                parsed.source_line = Some(idx + 1);
                build_position(&parsed, pass_rights_black, pass_rights_white).with_context(
                    || format!("invalid position on line {}: {}", idx + 1, trimmed),
                )?;
                let cmd = describe_position(&parsed);
                positions.push(parsed);
                commands.push(cmd);
            }
            if positions.is_empty() {
                bail!("no usable positions found in {}", path.display());
            }
            Ok((positions, commands))
        }
        (None, Some(sfen_arg)) => {
            let parsed = parse_position_line(sfen_arg).or_else(|_| parse_sfen_only(sfen_arg))?;
            build_position(&parsed, pass_rights_black, pass_rights_white)?;
            let cmd = describe_position(&parsed);
            Ok((vec![parsed], vec![cmd]))
        }
        (None, None) => {
            let parsed = ParsedPosition {
                startpos: true,
                sfen: None,
                moves: Vec::new(),
                source_line: None,
            };
            Ok((vec![parsed], vec!["position startpos".to_string()]))
        }
    }
}

/// `position ...` 形式の行をパースする。
pub fn parse_position_line(line: &str) -> Result<ParsedPosition> {
    let mut tokens = line.split_whitespace().peekable();
    if tokens.peek().is_some_and(|tok| *tok == "position") {
        tokens.next();
    }
    match tokens.next() {
        Some("startpos") => {
            let moves = parse_moves(tokens)?;
            Ok(ParsedPosition {
                startpos: true,
                sfen: None,
                moves,
                source_line: None,
            })
        }
        Some("sfen") => {
            let mut sfen_tokens = Vec::new();
            while let Some(token) = tokens.peek() {
                if *token == "moves" {
                    break;
                }
                sfen_tokens.push(tokens.next().unwrap().to_string());
            }
            if sfen_tokens.is_empty() {
                bail!("missing SFEN payload");
            }
            let moves = parse_moves(tokens)?;
            Ok(ParsedPosition {
                startpos: false,
                sfen: Some(sfen_tokens.join(" ")),
                moves,
                source_line: None,
            })
        }
        other => bail!("expected 'startpos' or 'sfen' after 'position', got {:?}", other),
    }
}

/// sfen 文字列だけが渡されたときの簡易パーサ。
pub fn parse_sfen_only(line: &str) -> Result<ParsedPosition> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        bail!("empty SFEN");
    }
    Ok(ParsedPosition {
        startpos: false,
        sfen: Some(trimmed.to_string()),
        moves: Vec::new(),
        source_line: None,
    })
}

/// moves トークン以降を USI 形式の指し手列として回収する。
pub fn parse_moves<'a, I>(iter: I) -> Result<Vec<String>>
where
    I: Iterator<Item = &'a str>,
{
    let mut iter = iter.peekable();
    match iter.peek() {
        Some(&"moves") => {
            iter.next();
            Ok(iter.map(|mv| mv.to_string()).collect())
        }
        Some(other) => bail!("expected 'moves' before move list, got '{other}'"),
        None => Ok(Vec::new()),
    }
}

// core の is_legal は生成済みの疑似合法手を前提とするため、外部入力には直接使わない。
// スタック上の完全合法手集合で検査し、空き升からの移動・持駒不足・行き所のない駒も排除する。
// 玉を省いた開始局面の棋譜も受け付けるため、玉の無い側の王手を既定の升への利きで判定しない生成を使う。
pub(crate) fn is_legal_game_move(pos: &Position, mv: Move) -> bool {
    let mut legal_moves = MoveList::new();
    generate_legal_allowing_missing_kings(pos, &mut legal_moves);
    // 生成手の上位ビットには駒情報があるが、USI から読んだ手にはない。
    legal_moves.iter().any(|legal| legal.raw() == mv.raw())
}

pub fn build_position(
    parsed: &ParsedPosition,
    pass_rights_black: Option<u8>,
    pass_rights_white: Option<u8>,
) -> Result<Position> {
    let mut pos = build_base_position(parsed, pass_rights_black, pass_rights_white)?;
    for mv in &parsed.moves {
        apply_start_move(&mut pos, mv)?;
    }
    Ok(pos)
}

pub(crate) fn build_base_position(
    parsed: &ParsedPosition,
    pass_rights_black: Option<u8>,
    pass_rights_white: Option<u8>,
) -> Result<Position> {
    let mut pos = Position::new();
    if parsed.startpos {
        pos.set_sfen(SFEN_HIRATE)?;
    } else if let Some(sfen) = &parsed.sfen {
        pos.set_sfen(sfen)?;
    } else {
        bail!("missing sfen payload");
    }
    // パス権利を有効化（先手または後手の少なくとも一方が指定されている場合）
    if pass_rights_black.is_some() || pass_rights_white.is_some() {
        let black = pass_rights_black.unwrap_or(0);
        let white = pass_rights_white.unwrap_or(0);
        pos.enable_pass_rights(black, white);
    }
    Ok(pos)
}

pub(crate) fn apply_start_move(pos: &mut Position, mv_str: &str) -> Result<(Move, bool)> {
    let mv = Move::from_usi(mv_str)
        .ok_or_else(|| anyhow!("invalid move in start position: {mv_str}"))?;
    if !is_legal_game_move(pos, mv) {
        bail!("illegal move '{mv_str}' in start position");
    }
    let gives_check = !mv.is_pass() && pos.gives_check(mv);
    pos.do_move(mv, gives_check);
    Ok((mv, gives_check))
}

/// 開始局面までに指された手数。SFEN の手数欄は次に指す手の番号なので 1 を引く。
pub fn plies_before_start(pos: &Position) -> u32 {
    u32::try_from(pos.game_ply().saturating_sub(1)).unwrap_or(0)
}

/// 総手数で数えた `max_moves` に対し、対局で 1 手も指せない開始局面を拒否する。
pub fn ensure_start_positions_within_max_moves(
    positions: &[ParsedPosition],
    max_moves: u32,
) -> Result<()> {
    for parsed in positions {
        let pos = build_position(parsed, None, None)?;
        let before = plies_before_start(&pos);
        if before >= max_moves {
            let origin =
                parsed.source_line.map_or_else(String::new, |line| format!(" (line {line})"));
            bail!(
                "start position{origin} has {before} plies played before it, not below --max-moves {max_moves}: {}",
                describe_position(parsed)
            );
        }
    }
    Ok(())
}

pub fn describe_position(parsed: &ParsedPosition) -> String {
    let mut buf = OsString::from("position ");
    if parsed.startpos {
        buf.push("startpos");
    } else if let Some(sfen) = &parsed.sfen {
        buf.push("sfen ");
        buf.push(sfen);
    }
    if !parsed.moves.is_empty() {
        buf.push(" moves ");
        buf.push(parsed.moves.join(" "));
    }
    buf.to_string_lossy().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_position_line_covers_startpos_and_sfen() {
        let parsed = parse_position_line("position startpos moves 7g7f 3c3d").unwrap();
        assert!(parsed.startpos);
        assert_eq!(parsed.moves, vec!["7g7f", "3c3d"]);

        let sfen_line = "position sfen lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1 moves 7g7f";
        let parsed_sfen = parse_position_line(sfen_line).unwrap();
        assert!(!parsed_sfen.startpos);
        assert_eq!(parsed_sfen.moves, vec!["7g7f"]);
        assert!(parsed_sfen.sfen.as_deref().is_some_and(|s| s.starts_with("lnsgkgsnl")));

        let parsed_sfen_only =
            parse_sfen_only("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
                .unwrap();
        assert!(parsed_sfen_only.sfen.is_some());
        assert!(parsed_sfen_only.moves.is_empty());
    }

    #[test]
    fn invalid_opening_moves_are_rejected_without_applying_them() {
        for line in [
            "startpos moves 7g7f 7g7f",
            "startpos moves R*5e",
            "startpos moves none",
            "sfen 4k4/9/9/9/9/9/9/9/4K4 b P 1 moves P*4a",
        ] {
            let parsed = parse_position_line(line).unwrap();
            assert!(build_position(&parsed, None, None).is_err(), "{line}");
        }
    }

    #[test]
    fn plies_before_start_counts_sfen_ply_and_opening_moves() {
        let plies = |line: &str| {
            plies_before_start(
                &build_position(&parse_position_line(line).unwrap(), None, None).unwrap(),
            )
        };
        assert_eq!(plies("startpos"), 0);
        assert_eq!(plies("startpos moves 7g7f 3c3d"), 2);
        assert_eq!(plies("sfen 4k4/9/9/9/9/9/9/9/4K4 w R 37 moves 5a4a"), 37);
        assert_eq!(plies("sfen 4k4/9/9/9/9/9/9/9/4K4 b R 0"), 0);
    }

    #[test]
    fn start_positions_at_or_beyond_max_moves_are_rejected() {
        let positions = [parse_position_line("startpos moves 7g7f 3c3d").unwrap()];
        assert!(ensure_start_positions_within_max_moves(&positions, 3).is_ok());
        assert!(ensure_start_positions_within_max_moves(&positions, 2).is_err());
    }

    #[test]
    fn parse_position_line_rejects_missing_moves_keyword() {
        assert!(parse_position_line("position startpos 7g7f").is_err());
    }
}
