from pathlib import Path
p=Path('crates/rshogi-core/src/nnue/layers.rs')
s=p.read_text()
k="                            let dot0 = if !FULL_RANGE {"
assert s.count(k)==1
p.write_text(s.replace(k,'''                            // 第2引数の最上位ビットが全て0なら、relaxed dot の結果は一意。
                            // 7bit 入力と符号付き重みの隣接2積の和は i16 に収まる。
                            #[cfg(target_feature = "relaxed-simd")]
                            if !FULL_RANGE {
                                acc0 = i32x4_relaxed_dot_i8x16_i7x16_add(w0, in_vec, acc0);
                                acc1 = i32x4_relaxed_dot_i8x16_i7x16_add(w1, in_vec, acc1);
                                acc2 = i32x4_relaxed_dot_i8x16_i7x16_add(w2, in_vec, acc2);
                                acc3 = i32x4_relaxed_dot_i8x16_i7x16_add(w3, in_vec, acc3);
                                continue;
                            }

'''+k))
