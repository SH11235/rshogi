"""Enumerate projection support and T×T monomials before clipping and quantization."""
from collections import Counter,defaultdict
def edges(n,mode):
    for s in range(2):
        for g in range(n//512):
            for i in range(256):
                if mode=='partial' and g>0: continue
                cross=mode in ('cross','crossrot')
                j=(i+64*g)%256 if mode.endswith('rot') else i
                base=256*g if mode=='full' else 0
                yield s,(s^(cross and g==1),0,i+base),(s^(cross and g!=0),1,j+base)
def report(n,m):
    e=list(edges(n,m))
    distinct=set((a,b) for _,a,b in e)
    assert len(distinct)==dict(partial=512,repeat=512,selfrot=n,cross=n-512,crossrot=n,signrot=n,full=n)[m]
    per_side={v for s,a,b in e if not s for v in (a,b)}
    neighbors=defaultdict(set)
    for a,b in distinct:
        neighbors[a].add(b)
        neighbors[b].add(a)
    nv=len(neighbors)
    components=[]
    while neighbors:
        start=next(iter(neighbors))
        todo=[start]
        nodes=0
        while todo:
            v=todo.pop()
            if v in neighbors:
                nodes+=1
                todo.extend(neighbors.pop(v))
        components.append(nodes)
    print(n,m,len(e),len(distinct),len(per_side),nv,len(components),max(components),sep=',')
print('FT,mode,products,unique_pairs,projection_rank_one,projection_rank_both,components,max_component')
for n in (1024,1536):
    for m in 'partial repeat selfrot cross crossrot signrot full'.split():
        report(n,m)
