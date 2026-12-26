use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

fn log_command(path: &str, line: &str) -> io::Result<()> {
    let mut log = OpenOptions::new().create(true).append(true).open(path)?;
    log.write_all(format!("[{}, {:?}]\n", std::process::id(), line).as_bytes())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = BTreeMap::<String, String>::new();
    let mut initial_threads: Option<String> = None;
    let mut key = String::new();
    let mut multipv = usize::MAX;
    let mut newgame = false;
    let mut ready = false;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    while let Ok(line) = rx.recv() {
        let line = line?;
        if let Some(path) = config.get("log") {
            log_command(path, &line)?;
        } else if line.starts_with("setoption name Threads value ") {
            initial_threads = Some(line.clone());
        }
        if line == "usi" {
            for name in ["FixtureFile", "EvalFile", "Threads", "USI_Hash", "MultiPV"] {
                println!("option name {name} type string default empty");
            }
            println!("usiok");
        } else if let Some(path) = line.strip_prefix("setoption name FixtureFile value ") {
            config = fs::read_to_string(path)?
                .lines()
                .filter_map(|l| l.split_once('\t'))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect();
            if let (Some(path), Some(command)) = (config.get("log"), initial_threads.take()) {
                log_command(path, &command)?;
            }
        } else if let Some(value) = line.strip_prefix("setoption name MultiPV value ") {
            multipv = value.parse()?;
        } else if line == "usinewgame" {
            newgame = true;
            ready = false;
        } else if line == "isready" {
            ready = newgame;
            println!("readyok");
        } else if let Some(sfen) = line.strip_prefix("position sfen ") {
            key = sfen.split_whitespace().take(3).collect::<Vec<_>>().join(" ");
        } else if line.starts_with("go ") {
            if !newgame || !ready {
                std::process::exit(9);
            }
            newgame = false;
            if config.get("crash_key") == Some(&key) {
                std::process::exit(8);
            }
            if let Some(path) = config.get("crash_once") {
                match OpenOptions::new().create_new(true).write(true).open(path) {
                    Ok(file) => {
                        drop(file);
                        std::process::exit(7);
                    }
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error.into()),
                }
            }
            let rows = config.get(&key).map(String::as_str).unwrap_or_default();
            let rows: Vec<_> = rows.split('|').filter(|r| !r.is_empty()).take(multipv).collect();
            let delay: f64 = config.get("delay").map(|v| v.parse()).transpose()?.unwrap_or(0.0);
            let release = config.get(&format!("release:{key}"));
            let started = Instant::now();
            let mut stopped = false;
            while started.elapsed().as_secs_f64() < delay
                || release.is_some_and(|path| !Path::new(path).exists())
            {
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(line) => {
                        let line = line?;
                        if let Some(path) = config.get("log") {
                            log_command(path, &line)?;
                        }
                        if line == "quit" {
                            return Ok(());
                        }
                        if line == "stop" {
                            println!("bestmove resign");
                            io::stdout().flush()?;
                            stopped = true;
                            break;
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            if stopped {
                continue;
            }
            let noisy = config.get("noisy").is_some_and(|s| s == "true");
            if noisy && let Some(row) = rows.first() {
                let mv = row.split_whitespace().next().ok_or("手がありません")?;
                println!("info depth 2 multipv 1 score cp 3 pv {mv}");
            }
            for (index, row) in rows.iter().enumerate() {
                let fields: Vec<_> = row.split_whitespace().collect();
                println!(
                    "info depth {} nodes 101 multipv {} score cp {} pv {}",
                    fields[2],
                    index + 1,
                    fields[1],
                    fields[0]
                );
            }
            if noisy && let Some(row) = rows.first() {
                let mv = row.split_whitespace().next().ok_or("手がありません")?;
                println!("info depth 99 nodes 150 multipv 1 score cp 12345 lowerbound pv {mv}");
            }
            let bestmove =
                rows.first().and_then(|r| r.split_whitespace().next()).unwrap_or("resign");
            println!("bestmove {bestmove}");
        } else if line == "quit" {
            break;
        }
        io::stdout().flush()?;
    }
    Ok(())
}
