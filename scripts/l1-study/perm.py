from pathlib import Path
import random, json
def columns(name):
    data=Path('sparse-data/'+name).read_bytes()
    n=len(data)//768
    assert n>=1000 and len(data)==n*768
    z=bytes([0]+[1]*255)
    return n,[int.from_bytes(data[i::768].translate(z),'little') for i in range(768)]
n,cols=columns('train')
def mask(g,c):
    v=0
    for i in g:v |= c[i]
    return v
def rate(p,n,c,k):
    return sum(mask(p[i:i+k],c).bit_count() for i in range(0,768,k))/(n*(768//k))
natural=list(range(768))
freq=sorted(natural,key=lambda i:(-cols[i].bit_count(),i))
remaining=set(natural)
groups=[]
while remaining:
    first=next(i for i in freq if i in remaining)
    remaining.remove(first)
    g=[first]
    m=cols[first]
    for _ in range(3):
        j=min(remaining,key=lambda i:((cols[i]|m).bit_count()-cols[i].bit_count(),(cols[i]|m).bit_count(),i))
        remaining.remove(j)
        g.append(j)
        m |= cols[j]
    groups.append(g)
# Minimize the number of active groups using pairwise swaps on calibration samples only.
rng=random.Random(526)
for step in range(3):
    rng.shuffle(groups)
    for a in range(len(groups)):
        for b in range(a):
            ga,gb=groups[a],groups[b]
            va=[mask(ga[:i]+ga[i+1:],cols) for i in range(4)]
            vb=[mask(gb[:i]+gb[i+1:],cols) for i in range(4)]
            best=mask(ga,cols).bit_count()+mask(gb,cols).bit_count()
            pick=None
            for i in range(4):
                for j in range(4):
                    score=(va[i]|cols[gb[j]]).bit_count()+(vb[j]|cols[ga[i]]).bit_count()
                    if score<best:best,pick=score,(i,j)
            if pick is not None:
                i,j=pick
                ga[i],gb[j]=gb[j],ga[i]
groups.sort(key=lambda g:-mask(g,cols).bit_count())
perm=sum(groups,[])
assert sorted(perm)==natural
Path('sparse-data/order').write_text(' '.join(map(str,perm)))
for name,(size,c) in [('train',(n,cols)),('test',columns('test'))]:
    for label,p in [('original',natural),('frequency',freq),('permuted',perm)]:
        print('DENSITY',json.dumps(dict(name=name,order=label,views=size,active={k:rate(p,size,c,k) for k in (1,4,16,32)})))
