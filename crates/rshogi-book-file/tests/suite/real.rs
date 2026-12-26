//! 手元の大きな定跡での照合。

use std::ops::ControlFlow;

use rshogi_book_file::book::{BookFile, Entry, Row};
use rshogi_book_file::key::Key;
use rshogi_book_file::layer::{Layer, Overlay};
use rshogi_book_file::parents::parents_of_all;
use rshogi_book_file::source::FileSource;

fn open(name: &str) -> BookFile<FileSource> {
    let path = std::env::var(name).expect(name);
    BookFile::open(FileSource::open(path).unwrap()).unwrap()
}

/// 同じ中身の `.db` と `.ybb` を、等間隔に抜き取った局面で突き合わせる。
///
/// `RSHOGI_BOOK_DB=<.db> RSHOGI_BOOK_YBB=<.ybb> cargo test --release -p rshogi-book-file -- --ignored real_`
#[test]
#[ignore = "RSHOGI_BOOK_DB と RSHOGI_BOOK_YBB の定跡ファイルが要る"]
fn real_db_and_ybb_have_the_same_rows() {
    let (db, ybb) = (open("RSHOGI_BOOK_DB"), open("RSHOGI_BOOK_YBB"));
    // `.ybb` に無い列と、収まらない値を揃える。
    let as_ybb = |entry: Entry| -> Vec<Row> {
        let fit = |row: Row| Row {
            value: row.value.clamp(i16::MIN.into(), i16::MAX.into()),
            scored: true,
            depth: row.depth.clamp(0, u16::MAX.into()),
            count: 0,
            ..row
        };
        entry.rows.into_iter().map(fit).collect()
    };
    const SAMPLES: u64 = 2000;
    let mut keys: Vec<Key> = Vec::new();
    for i in 0..SAMPLES {
        let from_db = db.entries_from(db.size() * i / SAMPLES).next();
        let from_ybb = ybb.entries_from(ybb.positions().unwrap() * i / SAMPLES).next();
        keys.extend(from_db.into_iter().chain(from_ybb).map(|entry| entry.unwrap().key));
    }
    let mut rows = 0;
    for key in &keys {
        let (left, right) = (db.find(key).unwrap().unwrap(), ybb.find(key).unwrap().unwrap());
        assert_eq!((left.key, right.key), (*key, *key));
        rows += right.rows.len();
        assert_eq!(as_ybb(left), as_ybb(right), "{}", key.sfen().unwrap());
        assert_eq!(db.find_either(&key.flipped().unwrap()).unwrap().unwrap().entry.key, {
            key.flipped().unwrap()
        });
    }
    println!("{} positions, {rows} rows", keys.len());
}

/// 抜き取った局面の手を全部進め、着いた先の親を探すと元の局面に戻る。
///
/// 環境変数と実行の仕方は [`real_db_and_ybb_have_the_same_rows`] と同じ。
#[test]
#[ignore = "RSHOGI_BOOK_DB と RSHOGI_BOOK_YBB の定跡ファイルが要る"]
fn real_parents_lead_back_to_sampled_positions() {
    let layer = Layer::new();
    let mut results = Vec::new();
    let ybb = open("RSHOGI_BOOK_YBB");
    const SAMPLES: u64 = 500;
    let positions = ybb.positions().unwrap();
    let sampled: Vec<Key> = (0..SAMPLES)
        .map(|i| ybb.entries_from(positions * i / SAMPLES).next().unwrap().unwrap().key)
        .collect();
    for book in [open("RSHOGI_BOOK_DB"), ybb] {
        let overlay = Overlay::new(&book, &layer, 0);
        let (mut children, mut edges) = (Vec::new(), Vec::new());
        for key in &sampled {
            let entry = book.find(key).unwrap();
            let (board, position) =
                (key.board().unwrap(), key.board().unwrap().position().unwrap());
            for row in entry.unwrap().rows {
                if row.mv.legal(&position).is_some() {
                    children.push(board.play(row.mv).unwrap().key().unwrap());
                    edges.push((*key, row.mv));
                }
            }
        }
        let all = parents_of_all(&overlay, &children, &mut |_| ControlFlow::Continue(())).unwrap();
        let mut found = Vec::new();
        for ((child, edge), parents) in children.iter().zip(&edges).zip(&all) {
            assert!(parents.iter().any(|parent| (parent.entry.key, parent.mv) == *edge));
            for parent in parents {
                let board = parent.entry.key.board().unwrap();
                assert!(parent.mv.legal(&board.position().unwrap()).is_some());
                assert_eq!(board.play(parent.mv).unwrap().key().unwrap(), *child);
                // 両方の向きで載っている局面は、そのままの向きが引ける。
                if !parent.flipped || book.find(&parent.entry.key).unwrap().is_none() {
                    let again = overlay.find_either(&parent.entry.key).unwrap().unwrap();
                    assert_eq!((&again.entry, again.flipped), (&parent.entry, parent.flipped));
                }
                found.push((*child, parent.entry.key, parent.mv, parent.flipped));
            }
        }
        results.push(found);
    }
    println!("{} parents of the children of {SAMPLES} positions", results[0].len());
    assert_eq!(results[0], results[1]);
}
