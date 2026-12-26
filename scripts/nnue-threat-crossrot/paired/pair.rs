// rustc -C target-cpu=x86-64-v3 -O pair.rs
use std::{arch::x86_64::*,hint::black_box,time::Instant};
#[inline]
fn orig(input:&[i32], output:&mut [u8]){
    let (squared, clipped) = output.split_at_mut(input.len());
    for ((squared, clipped), &value) in squared.iter_mut().zip(clipped).zip(input) {
        let wide = i64::from(value);
        *squared = ((wide * wide) >> 19).clamp(0, 127) as u8;
        *clipped = (value >> 6).clamp(0, 127) as u8;
    }
}
#[inline]
fn bound32(input:&[i32], output:&mut [u8]){
    let (squared, clipped) = output.split_at_mut(input.len());
    for ((squared, clipped), &value) in squared.iter_mut().zip(clipped).zip(input) {
        let z = value.clamp(-8192,8192);
        *squared = ((z * z) >> 19).clamp(0, 127) as u8;
        *clipped = (z >> 6).clamp(0, 127) as u8;
    }
}
#[inline]
fn packed(input:&[i32],output:&mut [u8]){
    assert!(cfg!(target_feature="avx2"));
    assert!((input.len()==16 || input.len()==64) && output.len()==input.len()*2);
    // Unaligned loads are 8 x i32 (AVX2) or 16 x i32 (AVX-512).
    // Each store covers 32 or 64 outputs, in either case within the checked lengths.
    unsafe{
        if input.len()==16 || !cfg!(target_feature="avx512bw") {
            let load=|i:usize| _mm256_loadu_si256(input.as_ptr().add(i).cast());
            let z=|i:usize|_mm256_packs_epi32(load(i),load(i+8));
            let sq=|x|_mm256_srli_epi16::<3>(_mm256_mulhi_epi16(x,x));
            let cl=|x|_mm256_max_epi16(_mm256_setzero_si256(),_mm256_srai_epi16::<6>(x));
            let mut store=|i:usize,x,y|{
                let v=_mm256_permutevar8x32_epi32(_mm256_packs_epi16(x,y),_mm256_setr_epi32(0,4,1,5,2,6,3,7));
                _mm256_storeu_si256(output.as_mut_ptr().add(i).cast(),v);
            };
            if input.len()==16{
                let a=z(0);
                store(0,sq(a),cl(a));
            } else {
                for i in [0,32]{
                    let (a,b)=(z(i),z(i+16));
                    store(i,sq(a),sq(b));
                    store(i+64,cl(a),cl(b));
                }
            }
        }else{
            let load=|i:usize| _mm512_loadu_si512(input.as_ptr().add(i).cast());
            let z=|i:usize|_mm512_packs_epi32(load(i),load(i+16));
            let sq=|x|_mm512_srli_epi16::<3>(_mm512_mulhi_epi16(x,x));
            let cl=|x|_mm512_max_epi16(_mm512_setzero_si512(),_mm512_srai_epi16::<6>(x));
            let order=_mm512_setr_epi32(0,4,8,12,1,5,9,13,2,6,10,14,3,7,11,15);
            let mut store=|i:usize,x,y|{
                let v=_mm512_permutexvar_epi32(order,_mm512_packs_epi16(x,y));
                _mm512_storeu_si512(output.as_mut_ptr().add(i).cast(),v);
            };
            let (a,b)=(z(0),z(32));
            store(0,sq(a),sq(b));
            store(64,cl(a),cl(b));
        }
    }
}
type Inputs=([i32;16],[i32;64]);
#[inline(never)]
fn pair<const MODE:usize>(i:&Inputs,o:&mut [u8;160]){
    let (l,r)=o.split_at_mut(32);
    let f=[orig,bound32,packed][MODE];
    f(&i.0,l);f(&i.1,r);
}
fn main(){
    let mut seed=19830u32;
    let mut rnd=||{
        seed^=seed<<13;seed^=seed>>17;seed^=seed<<5;
        seed as i32
    };
    let samples:Vec<Inputs>=(0..256).map(|_|(std::array::from_fn(|_|rnd()%8400),std::array::from_fn(|_|rnd()%8400))).collect();
    let mut out=[0u8;160];
    for n in 0..8192{
        let g=|k| n*16+k as i32-65536;
        let p=(std::array::from_fn(g),std::array::from_fn(|k| if n%2==0{rnd()}else{g(k)}));
        let mut reference=[0u8;160];
        pair::<0>(&p,&mut reference);pair::<1>(&p,&mut out);assert_eq!(reference,out);
        pair::<2>(&p,&mut out);assert_eq!(reference,out);
    }
    let steps=1024;
    let isa=if cfg!(target_feature="avx512bw"){"vnni"}else{"avx2"};
    let fs=[pair::<0>,pair::<1>,pair::<2>];
    for n in 0..301{
        for k in 0..3{
            let m=(k+n)%3;
            let f=fs[m];
            let t=Instant::now();
            for i in 0..steps {
                f(black_box(&samples[i&255]),black_box(&mut out));
            }
            let ns=t.elapsed().as_nanos() as f64 / steps as f64;
            if n>0 {println!("{},{},{},{:.4}",isa,n,["wide","clip32","mulhi"][m],ns);}
        }
    }
}
