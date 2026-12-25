"""Temporary WASI validation adapter; never merge into the product."""
from pathlib import Path
import sys

def once(s, old, new):
    assert s.count(old) == 1, old
    return s.replace(old,new,1)

if sys.argv[1] == "runner":
    p=Path("crates/rshogi-usi/src/main.rs")
    s=p.read_text()
    s=once(s, '''        let builder = thread::Builder::new().stack_size(SEARCH_STACK_SIZE);
        self.search_thread = Some(
            builder
                .spawn(move || {
                    let running_guard = running_guard;''', '''        // WASI preview1 does not spawn OS threads. Run exactly the same search closure synchronously.
        let (search, result) = (move || {
                    let running_guard = running_guard;''')
    s=once(s, '''                    (search, result)
                })
                .expect("failed to spawn search thread"),
        );''', '''                    (search, result)
                })();
        if tokens.contains(&"sparsegen") {
            let mv = result.best_move;
            if mv != Move::NONE && self.position.is_legal(mv) {
                let gives_check = self.position.gives_check(mv);
                self.position.do_move(mv, gives_check);
            }
        }
        self.search = Some(search);''')
    s=once(s, '''            "stop" => {
                self.cmd_stop();''', '''            "sparsegen" => {
                for _ in 0..81 {
                    println!("SPARSE_POS {}", self.position.to_sfen());
                    self.cmd_go(&["go", "depth", "5", "sparsegen"])?;
                }
            }
            "stop" => {
                self.cmd_stop();''')
    p.write_text(s)
