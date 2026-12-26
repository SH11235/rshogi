#!/usr/bin/env python3
"""両視点を同時に得る行順と比較用の Full 互換性テーブルを作る。"""
from pathlib import Path
from struct import pack, iter_unpack
from itertools import product
import json
from enumerate import (CLASSES,COLORS,SQUARES,ATTACKS,mirror,rot,norm,attacks,witness,
                       excluded,classify)
out=Path("data")
def load(name,fmt):return [x[0] for x in iter_unpack(fmt,(out/name).read_bytes())]
def write(name,fmt,arr):(out/name).write_bytes(pack('<'+str(len(arr))+fmt,*arr))
geo=load('geoid.u16','<H')
shapes=[(i//6561,(i//81)%81,i%81) for i,v in enumerate(geo) if v!=65535]
assert len(shapes)==6020
orbits=[(x,f,t) for x,f,t in shapes if (f,t)<(mirror(f),mirror(t))]
fixed=[(x,f,t) for x,f,t in shapes if (f,t)==(mirror(f),mirror(t))]
assert (len(orbits),len(fixed))==(2896,228)
NUM_DELTA=[sorted({t-f for i,f,t in shapes if i==x}) for x in CLASSES]
offset_base=[sum(len(d)*81 for d in NUM_DELTA[:x]) for x in CLASSES]
D=[(NUM_DELTA[x].index(v) if v in NUM_DELTA[x] else 255) for x in CLASSES for v in range(-80,81)]
F=[offset_base[x]+f*len(NUM_DELTA[x]) for x in CLASSES for f in SQUARES]
write('delta.u8','B',D)
write('source.u16','H',F)
def cid(x,f,t):
    v=D[x*161+t-f+80]
    assert v!=255
    return F[x*81+f]+v
def ptr(x,f,t): return (x*81+f)*81+t
def getlut(name):
    mask_list=[(1<<18)-1]*6020 if name=='full' else [m for (_,m) in iter_unpack('<II',(out/(name+'.lut')).read_bytes())]
    data=[0]*len(geo)
    compact=[0]*(sum(map(len,NUM_DELTA))*81)
    seen=set()
    n=0
    for x,f,t in orbits+fixed:
        fixed_axis=(f==mirror(f) and t==mirror(t))
        mask=mask_list[geo[ptr(x,f,t)]]
        if (x,f,t)==fixed[0]:threshold=n
        if mask==0:continue
        small=mask&0x3fff
        assert small|((small&0x1e0)<<9)==mask
        for m in [0] if fixed_axis else [0,1]:
            a,b=(f,t) if not m else (mirror(f),mirror(t))
            assert mask==mask_list[geo[ptr(x,a,b)]]
            tag=(n<<14) | small | (m<<31)
            assert tag<2**32 and tag>0
            data[ptr(x,a,b)]=tag
            compact[cid(x,a,b)]=tag
            assert cid(x,a,b) not in seen
            seen.add(cid(x,a,b))
        n+=mask.bit_count()*(1 if fixed_axis else 2)
    assert n < 2**17
    return data,compact,threshold,n*2
def decode(tag,threshold,b,a,h):
    low=tag&0x3fff
    mask=low|((low&0x1e0)<<9)
    if mask&(1<<b)==0:return -1
    q=(tag>>14)&0x1ffff
    p=int(q<threshold)
    rank=(mask&((1<<b)-1)).bit_count()
    return 2*(q+(rank<<p))+2*((tag>>31)^(h&p))+a

def main():
    results={}
    all_rows=[]
    for a,x,d,y in product(COLORS,CLASSES,COLORS,CLASSES):
        for f,t in [(f,t) for c,f,t in shapes if c==x]:
            u,v=(f,t) if a==0 else (rot(f),rot(t))
            all_rows.append((a,x,u,d,y,v))
    all_rows.sort(key=lambda r:(r[0],r[1],r[3],r[4],r[2],r[5]))
    with (out/'witness.bin').open('wb') as w:
        for r in all_rows:
            w.write(pack('<8B',*r,*witness(*r)))
    fullidx={e:i for i,e in enumerate(all_rows)}
    assert len(fullidx)==216720
    for name in ('full','exact','legal'):
        data,compact,threshold,new_count=getlut(name)
        write(name+'.flat','I',data)
        write(name+'.delta','I',compact)
        write(name+'.threshold','I',[threshold])
        if name=='full':
            def simplify(tag):
                if not tag:return 65535
                low=(tag>>14)&0x1ffff
                assert low%18==0
                return low//18|((tag>>31)<<15)
            write('full.u16','H',[simplify(x) for x in data])
            write('full.compact.u16','H',[simplify(x) for x in compact])
        perm=[]
        active=set()
        flags=0
        for a,x,f,d,y,t in all_rows:
            if name!='full' and excluded(x,y,a^d):continue
            u,v=norm(f,a),norm(t,a)
            tag=data[ptr(x,u,v)]
            assert tag==compact[cid(x,u,v)]
            b=(a^d)*9+y
            idx=decode(tag,threshold,b,a,0)
            expected=(name=='full' or classify(a,x,f,d,y,t) in
                     (('live','tie') if name=='legal' else ('live','tie','nifu','frozen_target')))
            assert (idx>=0)==expected
            if idx>=0:
                assert idx not in active
                active.add(idx)
                for h in COLORS:
                    ux,vx=(u,v) if h==0 else (mirror(u),mirror(v))
                    i=decode(tag,threshold,b,a,h)
                    assert i==decode(data[ptr(x,ux,vx)],threshold,b,a,0)
                    assert i^1==decode(tag,threshold,b,1-a,h)
                    assert idx^(2*int(h and (u!=mirror(u) or v!=mirror(v))))==i
                flags+=1
            perm.append(idx)
        assert flags==new_count and min(active)==0 and max(active)==new_count-1
        write(name+'.perm','i',perm)
        results[name]=dict(plane_threshold=threshold,live=new_count,fixed_rows=new_count-2*threshold,old=len(perm))
    maps=[]
    for i,e in enumerate(all_rows):
        a,x,f,d,y,t=e
        if classify(*e) in ('dedup','removed_block'):
            j=fullidx[d,y,t,a,x,f]
            assert classify(d,y,t,a,x,f) not in ('dedup','removed_block')
            maps.append((i,j))
    assert len(maps)==len(set(j for i,j in maps))==37936
    (out/'fold.u32').write_bytes(b''.join(pack('<II',i,j) for i,j in maps))
    results['delta']={'deltas':list(map(len,NUM_DELTA)),'class_stride_total':sum(map(len,NUM_DELTA)),
                      'entries':sum(map(len,NUM_DELTA))*81,'aux_bytes':len(F)*2+len(D)}
    (out/'orbit.json').write_text(json.dumps(results,indent=2)+'\n')
    print(json.dumps(results,indent=2))
if __name__=='__main__':main()
