from pathlib import Path
import sys
p=Path('engine/crates/rshogi-core/src/nnue/dense_concat.rs')
orig=p.with_suffix('.original')
if not orig.exists(): orig.write_bytes(p.read_bytes())
s=orig.read_text()
if sys.argv[1].startswith('fast'):
 t=Path('pair.rs').read_text()
 t=t[t.index('fn packed('):t.index('type Inputs')].replace('assert!(cfg!(target_feature="avx2"));','use std::arch::x86_64::*;')
 where='fn pair_activations(input: &[i32], output: &mut [u8]) {'
 s=s.replace(where,'''#[cfg(all(target_arch="x86_64",target_feature="avx2",target_feature="avx512bw"))]
'''+t+'\n#[inline]\n'+where+'''
    #[cfg(all(target_arch="x86_64",target_feature="avx2",target_feature="avx512bw"))]
    if matches!(input.len(),16|64) && output.len()==2*input.len() {
        return packed(input,output)
    }''')
p.write_text(s)
