//! 鍵・盤・手の変換を、`rshogi_core` の局面と `rshogi_book` の読み手に照らす。

use std::collections::BTreeMap;

use rshogi_book::{Book, flip_usi_move, flipped_key};
use rshogi_book_file::book::{BookFile, Format, Row};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::{Board, BookMove, Key};

use crate::common::{HIRATE, Rng, board, entry, legal_moves, random_positions, row, to_bytes};

fn strip_ply(sfen: &str) -> &str {
    sfen.rsplit_once(' ').unwrap().0
}

/// `rshogi_book` は PackedSfen を自分で作って引くので、当たれば鍵がビット単位で同じ。
#[test]
fn keys_boards_and_sfens_agree_with_the_engine_and_the_whole_book_reader() {
    let positions = random_positions(&mut Rng(1), 600);
    let mut entries = Vec::new();
    for (i, position) in positions.iter().enumerate() {
        let sfen = position.to_sfen();
        let key = Key::of(position).unwrap();
        assert_eq!(key.turn(), position.side_to_move());
        assert_eq!(key.sfen().unwrap(), strip_ply(&sfen));
        let board = key.board().unwrap();
        assert_eq!(board, Board::of(position));
        assert_eq!(board.key().unwrap(), key);
        assert_eq!(Board::from_sfen(&sfen).unwrap(), (board, position.game_ply() as u16));
        assert_eq!(strip_ply(&board.position().unwrap().to_sfen()), strip_ply(&sfen));

        let flipped = key.flipped().unwrap();
        assert_eq!(flipped.sfen().unwrap(), strip_ply(&flipped_key(&sfen).unwrap()));
        assert_eq!(flipped.flipped().unwrap(), key);
        entries.push(entry(key, vec![row("5e5d", i as i32)]));
    }
    let bytes = to_bytes(&entries, Format::Ybb { depth: false });
    let book = Book::from_bytes(&bytes, true).unwrap();
    for (i, position) in positions.iter().enumerate() {
        let moves = book.entry_moves(&position.to_sfen()).unwrap();
        assert_eq!(moves.iter().map(|m| m.value).collect::<Vec<_>>(), [i as i32]);
    }
}

#[test]
fn every_move16_reads_like_the_whole_book_reader() {
    let position = board(HIRATE).position().unwrap();
    for half in [0u16, 0x8000] {
        let raws: Vec<u16> = (0..0x8000).map(|raw| raw | half).collect();
        let row = |&raw| Row {
            mv: BookMove::from_raw(raw),
            ..row("", i32::from(raw & 0x7fff))
        };
        let entry = entry(Key::of(&position).unwrap(), raws.iter().map(row).collect());
        let bytes = to_bytes(&[entry], Format::Ybb { depth: false });
        let book = Book::from_bytes(&bytes, true).unwrap();
        // `none` と投了の行は落とされるので、残った行を値で突き合わせる。
        let expected: BTreeMap<i32, String> = book
            .entry_moves(&position.to_sfen())
            .unwrap()
            .into_iter()
            .map(|m| (m.value, m.move_usi))
            .collect();
        for raw in raws {
            let mv = BookMove::from_raw(raw);
            let usi = mv.usi();
            match expected.get(&i32::from(raw & 0x7fff)) {
                Some(text) => assert_eq!(&usi, text, "{raw:#x}"),
                None => assert!(["none", "resign"].contains(&usi.as_str()), "{raw:#x} {usi}"),
            }
            let again = BookMove::from_usi(&usi);
            assert_eq!(again.usi(), usi);
            assert_eq!(again.parts(), mv.parts());
            match flip_usi_move(&usi).filter(|_| mv.parts().is_some()) {
                Some(flipped) => assert_eq!(mv.flipped().usi(), flipped),
                None => assert_eq!(mv.flipped(), mv),
            }
            assert_eq!(mv.flipped().flipped().usi(), usi);
        }
    }
}

#[test]
fn legal_accepts_exactly_the_generated_moves_and_play_matches_do_move() {
    for mut position in random_positions(&mut Rng(3), 200).into_iter().step_by(10) {
        let mut expected: Vec<u16> = legal_moves(&position).iter().map(|mv| mv.raw()).collect();
        expected.sort_unstable();
        // 打つ手に成りの印が付いた値は、印を無視して読む。
        let mut accepted: Vec<u16> = (0..=u16::MAX)
            .filter_map(|raw| BookMove::from_raw(raw).legal(&position))
            .map(|mv| mv.raw())
            .collect();
        accepted.sort_unstable();
        accepted.dedup();
        assert_eq!(accepted, expected, "{}", position.to_sfen());

        let board = Board::of(&position);
        for raw in expected {
            let mv = BookMove::from_raw(raw);
            assert_eq!(BookMove::from_usi(&mv.usi()), mv);
            let next = board.play(mv).unwrap();
            let legal = mv.legal(&position).unwrap();
            let gives_check = position.gives_check(legal);
            position.do_move(legal, gives_check);
            assert_eq!(next, Board::of(&position));
            assert_eq!(next.key().unwrap(), Key::of(&position).unwrap());
            assert_eq!(next.flipped().key().unwrap(), next.key().unwrap().flipped().unwrap());
            position.undo_move(legal);
        }
    }
}

#[test]
fn unusable_moves_are_not_played() {
    let position = board(HIRATE).position().unwrap();
    let board = Board::of(&position);
    for usi in [
        "none", "resign", "win", "null", "5e5d", "3c3d", "P*5e", "5i6i", "7g7f+x", "7g", "",
    ] {
        let mv = BookMove::from_usi(usi);
        assert_eq!(mv.legal(&position), None, "{usi}");
        assert_eq!(board.play(mv), None, "{usi}");
    }
    assert_eq!(BookMove::from_usi("resign"), BookMove::RESIGN);
    assert_eq!(BookMove::from_usi("K*5e"), BookMove::NONE);
    assert_eq!(BookMove::from_usi("0a5e"), BookMove::NONE);
}

/// `.db` は、鍵から作る SFEN と同じ書き方の行だけを受け付ける。
#[test]
fn only_the_spelling_made_from_a_key_is_accepted() {
    let mut rng = Rng(5);
    let mut counts = [0; 3];
    for position in random_positions(&mut rng, 240).iter().step_by(3) {
        let sfen = position.to_sfen();
        for _ in 0..25 {
            let mut text = strip_ply(&sfen).as_bytes().to_vec();
            let at = rng.below(text.len() - 1);
            let letters = b"1234589/+PpLGgBr -\t";
            let letter = letters[rng.below(letters.len())];
            match rng.below(4) {
                0 => text[at] = letter,
                1 => text.insert(at, letter),
                2 => text.swap(at, at + 1),
                _ => drop(text.remove(at)),
            }
            let text = String::from_utf8(text).unwrap();
            let text = text.trim();
            let key = Board::from_sfen(text).and_then(|(board, _)| board.key());
            let opened = BookFile::open(format!("sfen {text}\n5i5h none 1\n").into_bytes());
            let kind = match key {
                Err(_) => 0,
                Ok(key) if key.sfen().unwrap() == text => 1,
                Ok(_) => 2,
            };
            counts[kind] += 1;
            let expected = match opened {
                Ok(_) => kind == 1,
                Err(Error::NotCanonical(_)) => kind == 2,
                Err(_) => kind == 0,
            };
            assert!(expected, "{text} {:?}", opened.err());
        }
    }
    assert!(counts.iter().all(|&count| count > 50), "{counts:?}");
}
