"""4行束の行間距離とページ共有率、4KiB境界スタートを仮定。"""
from struct import iter_unpack
from pathlib import Path
import csv
from collections import Counter
d=Path('data')
full=[p[0] for p in iter_unpack('<H',(d/'full.u16').read_bytes())]
inv=[0]*216720
for i,(j,) in enumerate(iter_unpack('<I',(d/'full.perm').read_bytes())):inv[j]=i
trace=[*iter_unpack('<8B',(d/'trace.bin').read_bytes())]
def rows(edge):
    a,x,f,c,y,t,h0,h1=edge
    if a:f,t=80-f,80-t
    tag=full[(x*81+f)*81+t]
    u=tag&0x7fff
    assert u<6020
    pair=int(u<5792)
    b=(a^c)*9+y
    r=2*(18*u+(b<<pair))+2*((tag>>15)^(h0&pair))+a
    s=r^1^(((h0^h1)&pair)<<1)
    return r,s,pair
def layout(edge):
    r,s,pair=rows(edge)
    yield 'current',inv[r],inv[s]
    for x in range(4):
        # 4行の順列。同じ数字のペアが同居するグループそのものは変えない
        def change(i):
            return i^(2*int(pair and (x>>(i&1))&1))
        yield 'order'+str(x),change(r),change(s)
def pages(i,w):
    return set(range(i*w//4096,(i*w+w-1)//4096+1))
with (d/'layout.csv').open('w') as out:
    csvout=csv.writer(out,lineterminator='\n')
    csvout.writerow(['width','order','adjacent','same_start_page','pages_per_dual'])
    for w in [512,1024,1536]:
        counts={}
        for e in trace:
            for name,r,s in layout(e):
                p,q=pages(r,w),pages(s,w)
                c=counts.setdefault(name,Counter())
                c['adjacent']+=abs(r-s)==1
                c['same_start_page']+=min(p)==min(q)
                c['pages_per_dual']+=len(p|q)
        for n,c in counts.items():
            csvout.writerow([w,n,c['adjacent'],c['same_start_page'],round(c['pages_per_dual']/len(trace),3)])
