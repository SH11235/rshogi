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
    p=Path("crates/rshogi-core/src/nnue/dynamic_halfkx.rs")
    s=p.read_text()
    s=once(s, "impl DynamicAffine {", """impl DynamicAffine {
    // The experiment is limited to exactly 1536 x 16; no native or other dimensions affected.
    fn sparse_layout(input_dim: usize, output_dim: usize) -> bool {
        cfg!(all(target_arch = "wasm32", target_feature = "simd128"))
            && input_dim == 1536 && output_dim == 16
    }
    fn file_index(input_dim: usize, output_dim: usize, padded: usize, index: usize) -> usize {
        if Self::sparse_layout(input_dim, output_dim) {
            let row = index / padded;
            let col = index % padded;
            (col / 4) * (output_dim * 4) + row * 4 + col % 4
        } else {
            index
        }
    }
""")
    s=once(s, """        for weight in weights.iter_mut() {
            reader.read_exact(&mut byte)?;
            *weight = byte[0] as i8;
        }""", """        for i in 0..weight_len {
            reader.read_exact(&mut byte)?;
            weights[Self::file_index(input_dim, output_dim, padded_input, i)] = byte[0] as i8;
        }""")
    s=once(s, "        self.weights[index]\n", """        self.weights[Self::file_index(self.input_dim, self.output_dim, self.padded_input, index)]
""")
    s=once(s, """        let (value, clamped) = super::net_delta::add_i8_delta(self.weights[index], delta);
        self.weights.make_mut()[index] = value;""", """        let index = Self::file_index(self.input_dim, self.output_dim, self.padded_input, index);
        let (value, clamped) = super::net_delta::add_i8_delta(self.weights[index], delta);
        self.weights.make_mut()[index] = value;""")
    # The experiment has no prepacked-nnue feature. Explicitly reject incompatible loads.
    s=once(s, "        let weights = packed.fc(reader, input_dim, output_dim, false)?;",
             """        let weights = packed.fc(reader, input_dim, output_dim, Self::sparse_layout(input_dim, output_dim))?;""")
    s=once(s, """        debug_assert!(output.len() >= self.output_dim);

        #[cfg(all(""", """        debug_assert!(output.len() >= self.output_dim);

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if Self::sparse_layout(self.input_dim, self.output_dim) {
            // SAFETY: the checked shape is 1536 x 16; all indices and vector accesses
            // are inside those arrays. Loader uses the same 4-byte block permutation.
            unsafe { self.propagate_sparse_1536x16(input, output); }
            return;
        }

        #[cfg(all(""")
    s=once(s, """    #[inline]
    pub(crate) fn propagate(&self, input: &[u8], output: &mut [i32]) {""", """    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[inline]
    unsafe fn propagate_sparse_1536x16(&self, input: &[u8], output: &mut [i32]) {
        use std::arch::wasm32::*;
        use super::layers::hadd_i32x4;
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

    #[inline]
    pub(crate) fn propagate(&self, input: &[u8], output: &mut [i32]) {""")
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
