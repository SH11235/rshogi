//! 照合用 fixture は 1 行に 1 局面を記録する JSONL。gzip 圧縮にも対応する。
//!
//! - `sfen` は着手前の局面。手番を含む。
//! - `previous` は「同」の判定に使う直前手の USI 表記。直前手がなければ省略または null。
//! - `moves` はその局面の全合法手。`usi` が指し手、`ki2` が先後記号付きの KI2、
//!   `kif` が先後記号を含まない KIF の期待値。
//! - `bod` は BOD 局面図の期待値。局面図を照合しない場合は省略または null。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};

use flate2::bufread::MultiGzDecoder;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Move};
use rshogi_notation::{
    NotationError, ParseMoveError, move_to_ki2, move_to_ki2_with_previous, move_to_kif, parse_move,
    parse_move_with_previous, position_to_bod,
};
use serde::Deserialize;

#[derive(Deserialize)]
struct Case {
    sfen: String,
    previous: Option<String>,
    moves: Vec<MoveCase>,
    bod: Option<String>,
}

#[derive(Deserialize)]
struct MoveCase {
    usi: String,
    ki2: String,
    kif: String,
}

fn check_cases(input: impl BufRead) {
    let mut positions = 0;
    let mut moves = 0;
    let mut diagrams = 0;
    let mut ambiguous_kif = 0;

    for line in input.lines() {
        let case: Case = serde_json::from_str(&line.unwrap()).unwrap();
        let mut pos = Position::new();
        pos.set_sfen(&case.sfen).unwrap_or_else(|err| panic!("{}: {err}", case.sfen));
        let previous_dest = case.previous.as_deref().map(|usi| Move::from_usi(usi).unwrap().to());
        let mark = if pos.side_to_move() == Color::Black {
            '▲'
        } else {
            '△'
        };
        if let Some(bod) = case.bod {
            assert_eq!(position_to_bod(&pos), bod, "BOD: {}", case.sfen);
            diagrams += 1;
        }

        let mut legal_moves = MoveList::new();
        generate_legal_all(&pos, &mut legal_moves);
        let actual: HashSet<_> = legal_moves.iter().map(|mv| mv.to_usi()).collect();
        let expected: HashSet<_> = case.moves.iter().map(|entry| &entry.usi).cloned().collect();
        assert_eq!(actual, expected, "合法手: {}", case.sfen);

        let mut kif_counts = HashMap::new();
        let mut ki2_labels = HashSet::new();
        let short_kif = |kif: &str| kif.split('(').next().unwrap().replace('　', "");
        for entry in &case.moves {
            *kif_counts.entry(short_kif(&entry.kif)).or_insert(0) += 1;
            ki2_labels.insert(entry.ki2.replace('　', ""));
        }

        for entry in &case.moves {
            let context = || format!("{} / {}", case.sfen, entry.usi);
            let mv = Move::from_usi(&entry.usi).unwrap();
            assert_eq!(
                move_to_ki2_with_previous(&pos, mv, previous_dest).unwrap(),
                entry.ki2,
                "KI2: {}",
                context()
            );
            assert_eq!(
                move_to_kif(&pos, mv, previous_dest).unwrap(),
                entry.kif,
                "KIF: {}",
                context()
            );
            let parse =
                |text: &str| parse_move_with_previous(&pos, text, previous_dest).map(Move::to_usi);
            assert_eq!(parse(&entry.ki2).as_ref(), Ok(&entry.usi), "KI2 復元: {}", context());
            assert_eq!(
                parse(&format!("{mark}{}", entry.kif)).as_ref(),
                Ok(&entry.usi),
                "KIF 復元: {}",
                context()
            );

            let short = short_kif(&entry.kif);
            let token = format!("{mark}{short}");
            let result = parse(&token);
            if kif_counts[&short] > 1 && !ki2_labels.contains(&token) {
                assert_eq!(result, Err(ParseMoveError::Ambiguous), "KIF の移動元: {}", context());
                ambiguous_kif += 1;
            } else {
                assert_eq!(result.as_ref(), Ok(&entry.usi), "移動元なし KIF 復元: {}", context());
            }
            moves += 1;
        }
        positions += 1;
    }

    assert!(positions > 0 && moves > 0);
    eprintln!(
        "{positions} 局面、KI2・KIF 各 {moves} 手、BOD {diagrams} 件一致。KI2 と移動元付き KIF の復元は各 {moves} 手一致。移動元なし KIF は {} 手一致、{ambiguous_kif} 手で曖昧エラー。",
        moves - ambiguous_kif
    );
}

#[test]
fn notation_fixture() {
    let fixture = include_bytes!("fixtures/notation_cases.jsonl.gz");
    check_cases(BufReader::new(MultiGzDecoder::new(fixture.as_slice())));
}

#[test]
#[ignore = "RSHOGI_NOTATION_CASES に全件照合用の JSONL または JSONL.gz を指定する"]
fn all_notation_cases() {
    let path = std::env::var_os("RSHOGI_NOTATION_CASES").expect(
        "全件照合には RSHOGI_NOTATION_CASES=/path/to/fixture.jsonl cargo test -p rshogi-notation -- --ignored を実行してください（JSONL.gz も指定できます）",
    );
    let mut reader = BufReader::new(File::open(path).unwrap());
    if reader.fill_buf().unwrap().starts_with(&[0x1f, 0x8b]) {
        check_cases(BufReader::new(MultiGzDecoder::new(reader)));
    } else {
        check_cases(reader);
    }
}

#[test]
fn parse_uses_history_and_checks_turn_and_legality() {
    let mut pos = Position::new();
    pos.set_hirate();
    assert_eq!(parse_move(&pos, "△７六歩"), Err(ParseMoveError::TurnMismatch));
    assert_eq!(parse_move(&pos, "▲７五歩"), Err(ParseMoveError::NoMatch));
    assert_eq!(parse_move(&pos, "▲５八金"), Err(ParseMoveError::Ambiguous));
    assert_eq!(parse_move(&pos, "▲５八金(59)"), Err(ParseMoveError::NoMatch));
    assert_eq!(parse_move(&pos, "▲同歩"), Err(ParseMoveError::NoMatch));

    for usi in ["7g7f", "3c3d", "8h2b+"] {
        let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
        pos.do_move(mv, pos.gives_check(mv));
    }
    let mv = Move::from_usi("3a2b").unwrap();
    assert_eq!(move_to_ki2(&pos, mv).unwrap(), "△同　銀");
    assert_eq!(parse_move(&pos, "△同　銀").unwrap().to_usi(), "3a2b");
}
#[test]
fn formatting_rejects_invalid_moves() {
    let mut pos = Position::new();
    pos.set_hirate();
    for (mv, error) in [
        (Move::PASS, NotationError::InvalidMove),
        (Move::NULL, NotationError::InvalidMove),
        (Move::WIN, NotationError::InvalidMove),
        (Move::NONE, NotationError::InvalidMove),
        (Move::from_u16(0x007f), NotationError::InvalidMove),
        (Move::from_u16(0x3f80), NotationError::InvalidMove),
        (Move::from_u16(0x4000), NotationError::InvalidMove),
        (Move::from_u16(0xc080), NotationError::InvalidMove),
        (Move::from_usi("5e5d").unwrap(), NotationError::EmptySource),
        (Move::from_usi("G*5e").unwrap(), NotationError::MissingHandPiece),
    ] {
        assert_eq!(move_to_kif(&pos, mv, None), Err(error));
        assert_eq!(move_to_ki2(&pos, mv), Err(error));
        assert_eq!(move_to_ki2_with_previous(&pos, mv, None), Err(error));
    }
}

#[test]
fn parse_accepts_kif_and_ki2_spellings() {
    let mut pos = Position::new();
    for (sfen, usi, spellings) in [
        ("k8/9/9/5+L3/9/9/9/9/8K b - 1", "4d5c", ["▲５三成香(44)", "▲５三杏(44)"]),
        ("k8/9/9/5+N3/9/9/9/9/8K b - 1", "4d5c", ["▲５三成桂(44)", "▲５三圭(44)"]),
        ("k8/9/9/5+S3/9/9/9/9/8K b - 1", "4d5c", ["▲５三成銀(44)", "▲５三全(44)"]),
        ("k8/9/9/6S2/9/9/9/9/8K b - 1", "3d3c", ["▲３三銀不成(34)", "▲３三銀不成"]),
        ("k8/9/9/9/9/4+R4/9/9/8K b - 1", "5f5e", ["▲５五竜(56)", "▲５五龍"]),
        ("k8/9/9/9/9/9/9/9/8K b - 1", "1i1h", ["▲１八王(19)", "▲１八玉"]),
        ("k8/9/9/9/9/4+R1+R2/9/9/8K b - 1", "5f4e", ["▲４五竜左", "▲４五龍左"]),
    ] {
        pos.set_sfen(sfen).unwrap();
        for text in spellings {
            assert_eq!(parse_move(&pos, text).map(Move::to_usi), Ok(usi.to_owned()), "{text}");
        }
    }
}

#[test]
fn parse_rejects_unpromotion_when_promotion_is_unavailable() {
    let mut pos = Position::new();
    pos.set_hirate();
    for text in ["▲７六歩不成(77)", "▲７六歩不成"] {
        assert_eq!(parse_move(&pos, text), Err(ParseMoveError::NoMatch), "{text}");
    }
    assert_eq!(parse_move(&pos, "▲７六歩(77)").unwrap().to_usi(), "7g7f");
}

#[test]
fn notation_round_trips_without_attacking_king() {
    let mut pos = Position::new();
    for (sfen, ki2) in [
        ("7k1/9/9/9/9/9/9/9/9 b G 1", "▲５五金"),
        ("7k1/9/9/9/9/4G4/9/9/9 b G 1", "▲５五金打"),
    ] {
        pos.set_sfen(sfen).unwrap();
        let mv = Move::from_usi("G*5e").unwrap();
        assert_eq!(move_to_kif(&pos, mv, None).unwrap(), "５五金打");
        assert_eq!(move_to_ki2(&pos, mv).unwrap(), ki2);
        for text in ["▲５五金打", ki2] {
            assert_eq!(parse_move(&pos, text).unwrap().to_usi(), "G*5e");
        }
    }
}
