"""Generate an isolated, static production benchmark per mapping, only on VNNI."""
import sys,pathlib
variant=sys.argv[1]
assert variant in ('fixed','fixed768','base','own','cross','full','cross768','check','check768','checkown','t768')
def source(path):
    p=pathlib.Path('engine/crates/'+path)
    backup=p.with_suffix('.original')
    if not backup.exists():backup.write_bytes(p.read_bytes())
    return p,backup.read_text()
p,s=source('rshogi-core/src/nnue/ls_l1_kernel.rs')
u,main=source('rshogi-usi/src/main.rs')
if variant in ('base','full','t768'):
    p.write_text(s);u.write_text(main);quit()
h=384 if '768' in variant else 256
own='own' in variant
main=main.replace('fn main() -> Result<()> {','''fn main() -> Result<()> {
    assert_eq!(std::env::var("SYNTHETIC_ONLY").as_deref(), Ok("1"));
    #[cfg(not(target_feature="avx512vnni"))]
    compile_error!("Lab: VNNI required");
''')
u.write_text(main)
start=s.index('    // register を固定')
s=s[:start]+'''
    // Each pointer must reference at least 64 valid i16 values.
    #[inline]
    unsafe fn lab_pack<const QA:i16,const SHIFT:i32>(
        p:*const i16,q:*const i16,a:*const i16,b:*const i16
    ) -> __m512i {
        unsafe {
            let sum = |x:*const i16,y:*const i16,i:usize| {
                let v = _mm512_add_epi16(_mm512_loadu_si512(x.add(i).cast()),
                                         _mm512_loadu_si512(y.add(i).cast()));
                _mm512_min_epi16(_mm512_max_epi16(v,_mm512_setzero_si512()),_mm512_set1_epi16(QA))
            };
            let f = |i| {let x=_mm512_mullo_epi16(sum(p,a,i),sum(q,b,i));match SHIFT {7=>_mm512_srli_epi16::<7>(x),9=>_mm512_srli_epi16::<9>(x),_=>unreachable!()}};
            _mm512_packus_epi16(f(0),f(32))
        }
    }
''' + s[start:]
s=s.replace('for (acc, threat, base) in [(us, us_threat, 0), (them, them_threat, N / 128)]','''for (acc, threat, peer, base) in [(us, us_threat, them_threat, 0), (them, them_threat, us_threat, N / 128)]''')
s=s.replace('let x = if THREAT && block',f'''const H:usize={h};
                    const OWN:bool={str(own).lower()};
                    const PART:bool={str(variant.startswith("fixed")).lower()};
                    let x = if THREAT && N==1536 && threat.len()==2*H {{
                        // H is a multiple of 64. All four blocks end within their halves.
                        let k=block*64;
                        if PART && k>=H {{
                            pack64::<N,false,QA,SHIFT>(acc.as_ptr(),acc.as_ptr(),k)
                        }} else {{
                        let g=k/H;
                        let i=k%H;
                        let j=(i+g*64)%H;
                        let a=if OWN || g!=1 {{threat}} else {{peer}};
                        let b=if OWN || g==0 {{threat}} else {{peer}};
                        lab_pack::<QA,SHIFT>(acc.as_ptr().add(k),acc.as_ptr().add(N/2+k),
                            a.as_ptr().add(i),b.as_ptr().add(H+j))
                        }}
                    }} else if THREAT && block''')
if variant.startswith('check'):
    call='fused_impl::<N, OUT, true, QA, SHIFT>(us, them, us_threat, them_threat, weights, biases)'
    s=s.replace(call,'''let result='''+call+''';
        let expand=|p:&[i16;N],a:&[i16],b:&[i16]| {
            let mut z=*p;
            let h=a.len()/2;
            for i in 0..h {
                z[i]=z[i].wrapping_add(a[i]);
                z[N/2+i]=z[N/2+i].wrapping_add(a[h+i]);
                z[h+i]=z[h+i].wrapping_add(b[i]);
                z[N/2+h+i]=z[N/2+h+i].wrapping_add(b[h+(i+64)%h]);
                if h==256 {
                    z[512+i]=z[512+i].wrapping_add(a[i]);
                    z[1280+i]=z[1280+i].wrapping_add(b[256+(i+128)%256]);
                }
            }
            z
        };
        let x=expand(us,us_threat,'''+('us_threat' if own else 'them_threat')+''');
        let y=expand(them,them_threat,'''+('them_threat' if own else 'us_threat')+''');
        assert_eq!(result, fused_impl::<N,OUT,false,QA,SHIFT>(&x,&y,&x,&y,weights,biases));
        static ONCE:std::sync::Once=std::sync::Once::new();
        ONCE.call_once(|| eprintln!("LAB_OK"));
        result''')
p.write_text(s)
