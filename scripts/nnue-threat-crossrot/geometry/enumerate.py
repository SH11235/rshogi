#!/usr/bin/env python3
"""ID6/7 の幾何的な行空間を 9×9 盤の規則だけから独立に再計算。"""
from collections import Counter, defaultdict
from itertools import product
from pathlib import Path
from struct import pack
import csv
import json

SQUARES=range(81)
CLASSES=range(9)
COLORS=range(2)
NAMES=("Pawn","Lance","Knight","Silver","GoldLike","Bishop","Rook","Horse","Dragon")
ATTACKS=[72,324,112,328,416,816,1296,1104,1552]
FULL_BOARD=(1<<81)-1
def rot(q): return 80-q
def mirror(q): return 9*(8-q//9)+q%9
def norm(q,c): return rot(q) if c else q
def key(q): return (abs(q//9-4),abs(q%9-4))

def attacks(ac,c,f,t):
    if f==t:return False
    x=abs(t//9-f//9)
    y=(f%9-t%9)*(1 if c==0 else -1)
    d=max(x,abs(y))
    diag=x==abs(y)
    line=x*y==0
    return (x==0 and y==1,
            x==0 and y>0,
            x==1 and y==2,
            d==1 and (y==1 or diag),
            d==1 and (y!=-1 or x==0),
            diag,line,
            diag or d==1,
            line or d==1)[ac]

def excluded(ac,dc,rel):
    return ((ac==0 and dc in (4,6,7,8)) or
            (ac==1 and dc in (6,8)) or
            (ac in (3,4) and dc in (7,8)) or
            (ac==5 and dc==7) or (ac==6 and dc==8) or
            (rel and ac==0 and dc in (1,3)))
def frozen(c,cl,sq): return norm(sq,c)%9 < (1 if cl in [0,1] else 2 if cl==2 else 0)
def classify(a,ac,f,d,dc,t):
    rev=attacks(dc,d,t,f)
    drop=rev and (ac<dc or ac==dc and key(f)<key(t))
    legal= not (frozen(a,ac,f) or frozen(d,dc,t) or (ac==dc==0 and a==d and f//9==t//9))
    if excluded(ac,dc,a^d):
        assert drop
        return 'removed_block'
    if drop: return 'dedup'
    if frozen(d,dc,t):return 'frozen_target'
    if not legal:return 'nifu'
    return 'tie' if rev and ac==dc and key(f)==key(t) else 'live'

def segment(f,t):
    dx=t//9-f//9
    dy=t%9-f%9
    n=max(abs(dx),abs(dy))
    if n<2 or (dx*dy and abs(dx)!=abs(dy)):return 0
    return sum(1<<(f+i*((t-f)//n)) for i in range(1,n))

attacks_bb={(c,x,f):sum(1<<t for t in SQUARES if attacks(x,c,f,t))
             for c,x,f in product(COLORS,CLASSES,SQUARES)}
king_bb=[sum(1<<t for t in SQUARES if max(abs(t%9-f%9),abs(t//9-f//9))<=1) for f in SQUARES]
def witness(a,ac,f,d,dc,t):
    # 利き線上に玉を置かない。相手の利きは空盤面の上界で避ける。
    blocked=(1<<f)|(1<<t)|segment(f,t)
    candidates=[(1<<45)-1, FULL_BOARD] # 先手玉の筋を1〜5に限定
    for c,x,p in ((a,ac,f),(d,dc,t)):
        candidates[1-c]&=~attacks_bb[c,x,p]
    k=(candidates[0]&~blocked)
    assert k
    b=(k&-k).bit_length()-1
    k=(candidates[1]&~blocked&~king_bb[b])
    assert k
    w=(k&-k).bit_length()-1
    return b,w

def run():
    out=Path("data")
    out.mkdir(exist_ok=True)
    all_edges={(a,c):[(f,t) for f in SQUARES for t in SQUARES if attacks(c,a,f,t)]
       for a,c in product(COLORS,CLASSES)}
    for (a,c),es in all_edges.items(): assert len(es)==ATTACKS[c]
    stats=Counter()
    by_class=defaultdict(Counter)
    masks=[]
    table={}
    orient=[]
    for ac in CLASSES:
        for f,t in all_edges[0,ac]:
            assert not frozen(0,ac,f)
            bymode=[0,0]
            for d,dc in product(COLORS,CLASSES):
                label=classify(0,ac,f,d,dc,t)
                assert label==classify(1,ac,rot(f),1-d,dc,rot(t))
                assert label==classify(0,ac,mirror(f),d,dc,mirror(t))
                if label not in ('removed_block','dedup'): bymode[0]|=1<<(d*9+dc)
                if label in ('live','tie'): bymode[1]|=1<<(d*9+dc)
            table[ac,f,t]=len(masks)
            masks.append(bymode)
            orient.append((ac,f,t))
    assert len(masks)==6020
    offsets=[]
    for m in range(2):
        n=0
        offsets.append([])
        for mask in masks:
            offsets[m].append(n)
            n+=mask[m].bit_count()
    def convert(a,ac,f,d,dc,t,m):
        i=table[ac,norm(f,a),norm(t,a)]
        flag=1<<((a^d)*9+dc)
        if not (masks[i][m]&flag):return -1
        q=offsets[m][i]+(masks[i][m]&(flag-1)).bit_count()
        return 2*q+a
    rows=[[],[]]
    perm=[{},{}]
    tie=[]
    groups=Counter()
    self_mirrors=0
    ft_min=10**6
    old=0
    old_index={}
    with (out/'cross.bin').open('wb') as audit:
        for a,ac,d,dc in product(COLORS,CLASSES,COLORS,CLASSES):
            kept=0
            ex=excluded(ac,dc,a^d)
            for f,t in all_edges[a,ac]:
                assert not frozen(a,ac,f)
                label=classify(a,ac,f,d,dc,t)
                stats[label]+=1
                by_class[ac][label]+=1
                if label=='removed_block':continue
                old_index[a,ac,f,d,dc,t]=old
                b,w=witness(a,ac,f,d,dc,t)
                audit.write(pack('<8B',a,ac,f,d,dc,t,b,w))
                for m in range(2):
                    y=convert(a,ac,f,d,dc,t,m)
                    assert (y>=0)==(label in (('live','tie') if m else ('live','tie','nifu','frozen_target')))
                    rows[m].append(y)
                    if y>=0:
                        assert y^1==convert(1-a,ac,rot(f),1-d,dc,rot(t),m)
                        assert y not in perm[m]
                        perm[m][y]=old
                if label=='tie':tie.append((a,ac,f,d,dc,t))
                if label in ('live','tie'):
                    kept+=1
                    if mirror(f)==f and mirror(t)==t:self_mirrors+=1
                old+=1
            if not ex:
                groups['empty' if kept==0 else 'partial' if kept<len(all_edges[a,ac]) else 'full']+=1
    assert old==198288 and sum(stats.values())==216720
    ties_by_class=Counter()
    tie_pairs=[]
    for a,ac,f,d,dc,t in tie:
        i=old_index[a,ac,f,d,dc,t]
        j=old_index[d,dc,t,a,ac,f]
        assert i!=j and rows[1][j]>=0
        if i<j:
            ties_by_class[NAMES[ac]]+=1
            tie_pairs.append((i,j))
    assert len(tie_pairs)*2==len(tie)
    for m,label in enumerate(['exact','legal']):
        assert sorted(perm[m].keys())==list(range(len(perm[m])))
        (out/(label+'.i32')).write_bytes(pack('<'+'i'*old,*rows[m]))
        (out/(label+'.lut')).write_bytes(b''.join(pack('<II',offsets[m][i],mask[m]) for i,mask in enumerate(masks)))
        lut=[65535]*(9*81*81)
        for (ac,f,t),i in table.items():lut[(ac*81+f)*81+t]=i
        (out/'geoid.u16').write_bytes(pack('<'+'H'*len(lut),*lut))
    with (out/'by_class.csv').open('w') as h:
        w=csv.writer(h)
        keys=['removed_block','dedup','frozen_target','nifu','tie','live']
        w.writerow(['class',*keys])
        for ac in CLASSES:w.writerow([NAMES[ac],*[by_class[ac][k] for k in keys]])
    summary=dict(geometry=dict(stats),old_rows=old,exact=len(perm[0]),legal=len(perm[1]),
        legal_folding_ties=len(perm[1])-len(tie_pairs),ties_by_class=dict(ties_by_class),
        groups=dict(groups),mirrored_fixed=self_mirrors,mirror_orbits=(len(perm[1])+self_mirrors)//2)
    (out/'counts.json').write_text(json.dumps(summary,indent=2)+'\n')
    print(json.dumps(summary,indent=2))
if __name__=='__main__':run()
