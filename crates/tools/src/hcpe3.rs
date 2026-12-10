//! HCPE3 の対局ヘッダー、着手ヘッダー、候補手を読み書きする。

use std::io::{self, Read, Write};
use std::path::Path;

use regex::Regex;
use rshogi_core::movegen::MoveList;
use rshogi_core::position::Position;
use rshogi_core::types::Move;

use crate::packed_sfen::{move_to_hcpe_move16, unpack_hcp};

pub mod relabel;

const GAME_HEADER_SIZE: usize = 36;
const RESULT_MASK: u8 = 0b11;

/// 開始局面、手数、勝敗、終局理由。
pub struct GameHeader {
    pub hcp: [u8; 32],
    pub move_count: u16,
    pub result: u8,
    /// 勝敗の下位 2 bit を除いた終局理由フラグ。
    pub end_flags: u8,
    /// 対戦相手や手数上限を含む対局情報の生バイト。
    pub game_info: u8,
}

/// 実着手、評価値、直後に続く候補手の数。
pub struct MoveHeader {
    pub move16: u16,
    pub eval: i16,
    pub candidate_count: u16,
}

/// 対局の先頭にヘッダーを書き込む。
pub fn write_game_header(writer: &mut impl Write, header: &GameHeader) -> io::Result<()> {
    let mut bytes = [0; GAME_HEADER_SIZE];
    bytes[..32].copy_from_slice(&header.hcp);
    bytes[32..34].copy_from_slice(&header.move_count.to_le_bytes());
    bytes[34] = header.result | header.end_flags;
    bytes[35] = header.game_info;
    writer.write_all(&bytes)
}

/// 実着手と評価値に続けて、候補手と訪問数を書き込む。
pub fn write_ply(
    writer: &mut impl Write,
    move16: u16,
    eval: i16,
    candidates: &[(u16, u16)],
) -> io::Result<()> {
    let count = u16::try_from(candidates.len()).map_err(io::Error::other)?;
    let mut header = [0; 6];
    header[..2].copy_from_slice(&move16.to_le_bytes());
    header[2..4].copy_from_slice(&eval.to_le_bytes());
    header[4..].copy_from_slice(&count.to_le_bytes());
    writer.write_all(&header)?;
    for &(code, visits) in candidates {
        let mut entry = [0; 4];
        entry[..2].copy_from_slice(&code.to_le_bytes());
        entry[2..].copy_from_slice(&visits.to_le_bytes());
        writer.write_all(&entry)?;
    }
    Ok(())
}

/// 対局の境界での EOF だけを正常終了として扱う。
pub fn read_game_header(reader: &mut impl Read) -> io::Result<Option<GameHeader>> {
    let mut header = [0u8; GAME_HEADER_SIZE];
    let mut filled = 0;
    while filled < GAME_HEADER_SIZE {
        match reader.read(&mut header[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("対局ヘッダが途中で終わっています ({filled}/{GAME_HEADER_SIZE} byte)"),
                ));
            }
            Ok(n) => filled += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let mut hcp = [0u8; 32];
    hcp.copy_from_slice(&header[..32]);
    let result = header[34] & RESULT_MASK;
    if result > 2 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("不正な勝敗値: result={:#04x}", header[34]),
        ));
    }
    Ok(Some(GameHeader {
        hcp,
        move_count: u16::from_le_bytes([header[32], header[33]]),
        result,
        end_flags: header[34] & !RESULT_MASK,
        game_info: header[35],
    }))
}

/// 次の着手ヘッダーを読み、候補手列の手前に進める。
pub fn read_move_header(reader: &mut impl Read) -> io::Result<MoveHeader> {
    let mut info = [0u8; 6];
    reader.read_exact(&mut info)?;
    Ok(MoveHeader {
        move16: u16::from_le_bytes([info[0], info[1]]),
        eval: i16::from_le_bytes([info[2], info[3]]),
        candidate_count: u16::from_le_bytes([info[4], info[5]]),
    })
}

/// 候補手を一つ読み、HCPE3 の着手コードと訪問数を返す。
pub fn read_candidate(reader: &mut impl Read) -> io::Result<(u16, u16)> {
    let mut entry = [0u8; 4];
    reader.read_exact(&mut entry)?;
    Ok((
        u16::from_le_bytes([entry[0], entry[1]]),
        u16::from_le_bytes([entry[2], entry[3]]),
    ))
}

/// 訪問数を保存しない変換向けに、候補手列を検査しながら読み飛ばす。
pub fn skip_candidates(reader: &mut impl Read, count: u16) -> io::Result<()> {
    let skip = u64::from(count) * 4;
    let skipped = io::copy(&mut reader.by_ref().take(skip), &mut io::sink())?;
    if skipped != skip {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "候補手の列が途中で終わっています",
        ));
    }
    Ok(())
}

/// HCP を復元し、対局の開始局面を返す。
pub fn start_position(hcp: &[u8; 32]) -> io::Result<Position> {
    let sfen = unpack_hcp(hcp).map_err(|error| {
        io::Error::new(io::ErrorKind::InvalidData, format!("HuffmanCodedPos デコード失敗: {error}"))
    })?;
    let sfen = format!("{} 1", sfen.rsplit_once(' ').map(|(prefix, _)| prefix).unwrap_or(&sfen));
    let mut pos = Position::new();
    pos.set_sfen(&sfen).map_err(|error| {
        io::Error::new(io::ErrorKind::InvalidData, format!("SFEN パース失敗 ({sfen}): {error}"))
    })?;
    Ok(pos)
}

/// 合法手数の上限。候補手数がこれを超える入力は壊れているとみなす。
pub const MAX_LEGAL_MOVES: usize = 593;

/// 1 手分の実着手、評価値。
pub struct PlyRecord {
    pub move16: u16,
    pub eval: i16,
    candidates: std::ops::Range<usize>,
}

/// 1 対局分の着手と候補手。対局をまたいで確保済みの領域を使い回す。
#[derive(Default)]
pub struct GameRecord {
    plies: Vec<PlyRecord>,
    candidates: Vec<(u16, u16)>,
}

impl GameRecord {
    /// 実着手と対応する候補手列を順に返す。訪問数 0 の候補も含む。
    pub fn plies(&self) -> impl ExactSizeIterator<Item = (&PlyRecord, &[(u16, u16)])> + Clone {
        self.plies.iter().map(|ply| (ply, &self.candidates[ply.candidates.clone()]))
    }
}

/// 次の対局を `record` に読み込み、対局ヘッダーを返す。対局の境界での EOF は `None`。
pub fn read_game(
    reader: &mut impl Read,
    record: &mut GameRecord,
) -> io::Result<Option<GameHeader>> {
    let Some(header) = read_game_header(reader)? else {
        return Ok(None);
    };
    record.plies.clear();
    record.candidates.clear();
    for _ in 0..header.move_count {
        let info = read_move_header(reader)?;
        if usize::from(info.candidate_count) > MAX_LEGAL_MOVES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "候補手数が合法手数の上限を超えています",
            ));
        }
        let start = record.candidates.len();
        for _ in 0..info.candidate_count {
            record.candidates.push(read_candidate(reader)?);
        }
        record.plies.push(PlyRecord {
            move16: info.move16,
            eval: info.eval,
            candidates: start..record.candidates.len(),
        });
    }
    Ok(Some(header))
}

/// 対局の内容が不正（非合法な実着手・候補手、重複候補）であることを表す。
/// 入出力の失敗と区別して、対局単位の除外に使う。
#[derive(Debug)]
pub struct InvalidGame(pub String);

impl std::fmt::Display for InvalidGame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for InvalidGame {}

/// HCPE3 の着手コードに対応する合法手を探す。
pub fn find_legal_move(legal_moves: &MoveList, move16: u16) -> Option<Move> {
    legal_moves
        .iter()
        .copied()
        .find(|&candidate| move_to_hcpe_move16(candidate) == move16)
}

/// 入力ファイルの系列名。`pattern` があればファイル名に当て、最初の capture（無ければ一致全体）を返す。
/// `pattern` が無ければ入力パスをそのまま系列名にする。
pub fn source_label(path: &Path, pattern: Option<&Regex>) -> io::Result<String> {
    let Some(pattern) = pattern else {
        return Ok(path.to_string_lossy().into_owned());
    };
    let name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_default();
    let captures = pattern.captures(&name).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} が系列名の正規表現に一致しません"),
        )
    })?;
    let matched = captures.get(1).or_else(|| captures.get(0));
    Ok(matched.map(|found| found.as_str().to_owned()).unwrap_or_default())
}

/// 着手後の局面が直近 16 手の非連続王手反復または持駒の優劣に当たるかを返す。
pub fn excluded_by_recent_repetition(position: &Position) -> bool {
    let index = position.state_index();
    let current = position.state();
    for distance in (4..=index.min(16)).step_by(2) {
        let previous = position.state_at(index - distance);
        if previous.board_key != current.board_key {
            continue;
        }
        if current.hand_snapshot == previous.hand_snapshot {
            // 実着手を評価するため、王手の継続数は着手直前のものを使う。
            return position
                .state_at(index - 1)
                .continuous_check
                .iter()
                .all(|&checks| checks < distance as i32);
        }
        if current.hand_snapshot.is_superior_or_equal(previous.hand_snapshot)
            || previous.hand_snapshot.is_superior_or_equal(current.hand_snapshot)
        {
            return true;
        }
    }
    false
}
