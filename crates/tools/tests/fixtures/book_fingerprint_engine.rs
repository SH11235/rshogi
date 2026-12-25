use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};

fn main() -> io::Result<()> {
    let mut options = BTreeMap::<String, String>::new();
    for line in io::stdin().lock().lines() {
        let line = line?;
        match line.as_str() {
            "usi" => {
                for name in ["EvalFile", "ModelFile", "BookFile", "USI_Hash", "Threads"] {
                    println!("option name {name} type string default <empty>");
                }
                println!("usiok");
            }
            "isready" => {
                for name in ["EvalFile", "ModelFile"] {
                    if let Some(value) = options.get(name) {
                        std::fs::read(value)?;
                    }
                }
                println!("readyok");
            }
            "quit" => break,
            _ if line.starts_with("setoption name ") => {
                if let Some((name, value)) = line[15..].split_once(" value ") {
                    options.insert(name.to_owned(), value.to_owned());
                }
            }
            _ if line.starts_with("go ") => {
                if let Some(path) = std::env::var_os("BOOK_FINGERPRINT_GO_LOG") {
                    let mut log =
                        std::fs::OpenOptions::new().create(true).append(true).open(path)?;
                    writeln!(log, "go")?;
                }
                println!("info depth 1 score cp 7 nodes 1 pv 7g7f");
                println!("bestmove 7g7f");
            }
            _ => {}
        }
        io::stdout().flush()?;
    }
    Ok(())
}
