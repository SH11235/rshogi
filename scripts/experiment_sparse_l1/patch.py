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
elif sys.argv[1] in ("candidate","trace","gate"):
    p=Path("crates/rshogi-core/src/nnue/layers.rs")
    s=p.read_text()
    s=once(s, "        uses_scrambled_weights(OUTPUT_DIM)", """        uses_scrambled_weights(OUTPUT_DIM)
            || (cfg!(all(target_arch = "wasm32", target_feature = "simd128",
                         feature = "mode-specific", feature = "layerstacks-1536x15x64",
                         not(feature = "nnue-threat"), not(feature = "nnue-psqt")))
                && INPUT_DIM == 1536 && OUTPUT_DIM == 16)""")
    s=once(s, """            const { assert!(!Self::should_use_scrambled_weights()) };
            // SAFETY:
            // - 入力・重みの長さは propagate_impl の先頭で検証済み
            // - WASM SIMD128""", """            if Self::should_use_scrambled_weights() {
                // SAFETY: wasm scrambled layout is selected only for the exact 1536x16 shape.
                unsafe { self.propagate_sparse_1536x16(input, output); }
                return;
            }
            // SAFETY:
            // - 入力・重みの長さは propagate_impl の先頭で検証済み
            // - WASM SIMD128""")
    s=once(s, """    fn propagate_impl<const FULL_RANGE: bool>(&self, input: &[u8], output: &mut [i32; OUTPUT_DIM]) {""", """    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[inline]
    unsafe fn propagate_sparse_1536x16(&self, input: &[u8], output: &mut [i32]) {
        use std::arch::wasm32::*;
        // SAFETY: input >= 1536, weights = 1536*16, output >= 16;
        // mask lanes index 4-byte blocks in 0..384.
        unsafe {
            let inp = input.as_ptr();
            let weights = self.weights.as_ptr();
            let mut indices = [0u16; 384];
            let mut len = 0;
            for i in 0..96 {
                let v = v128_load(inp.add(i * 16).cast());
                let mut mask = i32x4_bitmask(i32x4_ne(v, i32x4_splat(0))) as u32;
                while mask != 0 {
                    let lane = mask.trailing_zeros() as usize;
                    *indices.get_unchecked_mut(len) = (i * 4 + lane) as u16;
                    len += 1;
                    mask &= mask - 1;
                }
            }
            /* TRACE_INSERT */
            let z = i32x4_splat(0);
            let (mut a0, mut a1, mut a2, mut a3, mut a4, mut a5, mut a6, mut a7) =
                (z,z,z,z,z,z,z,z);
            for &idx in &indices[..len] {
                let idx = idx as usize;
                let x = i16x8_extend_low_u8x16(i32x4_splat(inp.add(idx * 4).cast::<i32>().read_unaligned()));
                let w = weights.add(idx * 64);
                macro_rules! pair {
                    ($offset:expr, $a:ident, $b:ident) => {{
                        let v = v128_load(w.add($offset).cast());
                        $a = i32x4_add($a, i32x4_dot_i16x8(x, i16x8_extend_low_i8x16(v)));
                        $b = i32x4_add($b, i32x4_dot_i16x8(x, i16x8_extend_high_i8x16(v)));
                    }}
                }
                pair!(0,a0,a1);
                pair!(16,a2,a3);
                pair!(32,a4,a5);
                pair!(48,a6,a7);
            }
            for (group,(a,b)) in [(a0,a1),(a2,a3),(a4,a5),(a6,a7)].into_iter().enumerate() {
                let bias = v128_load(self.biases.as_ptr().add(group * 4).cast());
                v128_store(output.as_mut_ptr().add(group * 4).cast(),
                    i32x4_add(hadd_i32x4(a,b),bias));
            }
        }
    }

    fn propagate_impl<const FULL_RANGE: bool>(&self, input: &[u8], output: &mut [i32; OUTPUT_DIM]) {""")
    if sys.argv[1] == "gate":
        a=s.index("            let mut indices = [0u16; 384];")
        b=s.index("            let z = i32x4_splat(0);",a)
        s=s[:a]+s[b:]
        s=once(s, """            for &idx in &indices[..len] {
                let idx = idx as usize;
                let x = i16x8_extend_low_u8x16(i32x4_splat(inp.add(idx * 4).cast::<i32>().read_unaligned()));""",
                """            for idx in 0..384 {
                let word = inp.add(idx * 4).cast::<i32>().read_unaligned();
                if word == 0 { continue; }
                let x = i16x8_extend_low_u8x16(i32x4_splat(word));""")
    if sys.argv[1] == "trace":
        s=s.replace("/* TRACE_INSERT */", """{
            use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
            static CALLS: AtomicUsize = AtomicUsize::new(0);
            static ACTIVE: AtomicUsize = AtomicUsize::new(0);
            let c = CALLS.fetch_add(1, Relaxed) + 1;
            let a = ACTIVE.fetch_add(len, Relaxed) + len;
            if c.is_multiple_of(4096) {
                eprintln!("SPARSE_DENSITY calls={c} active4={a} total4={}", c * 384);
            }
        }""")
    p.write_text(s)
else:
    raise SystemExit("runner|candidate|trace")
