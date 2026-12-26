"""Verify pre-folded HM row replacement and quantify row coverage (one scalar lane)."""
from collections import Counter
from itertools import islice
from random import Random
import csv
a=Random(4)
B=73305
gold=[a.randint(-100,100) for _ in range(B)]
corr=[a.randint(-27,27) for _ in range(648)]
def unpack(i):
 k,r=divmod(i-B,648)
 assert 0<=r<648 and 0<=k<45
 return k*1629+738+r%162,r
def fused(i):
 if i<B:return gold[i]
 g,r=unpack(i)
 return gold[g]+corr[r]
table=list(map(fused,range(B+45*648)))
assert min(table)>=-127 and max(table)<=127
pools=[Counter(),Counter(),Counter()]
nonzero=0
for sample,line in enumerate(islice(csv.reader(open('train.tsv'),delimiter='\t'),4,None)):
 for j in (1,4):
  direct,shared,full=[list(map(int,v.split(','))) if v else [] for v in line[j:j+3]]
  assert len(shared)==len(full)==40
  assert [i-B for i in shared if i>=B]==direct
  extra=[i for i in full if i>=B]
  g=[unpack(i)[0] if i>=B else i for i in full]
  r=[unpack(i)[1] for i in extra]
  assert len(extra)==len(direct)
  assert sum(table[i] for i in full)==sum(gold[i] for i in g)+sum(corr[i] for i in r)
  pools[0].update(direct);pools[1].update(r);pools[2].update(extra);nonzero+=bool(r)
print('view states',2*(sample+1),'nonempty',nonzero)
for key,c,n in zip(['direct','HM-correction','HM-full'],pools,[648,648,29160]):
 print(key,'hits',c.total(),'observed',len(c),'of',n,'singletons',sum(x==1 for x in c.values()))
