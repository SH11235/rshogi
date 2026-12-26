from collections import defaultdict
from statistics import median,quantiles
from math import log,exp
import json,sys,random
d=defaultdict(dict)
for line in open(sys.argv[1]):
 k,v,i,n,w,t,c=json.loads(line)
 assert (k,i) not in d[v]
 d[v][k,i]=(n,w,t,c)
def compare(a,b):
 assert d[a].keys()==d[b].keys() and len(d[b])>0
 mistakes=[k for k in d[a] if d[a][k][2]!=d[b][k][2] or d[a][k][0]!=d[b][k][0]]
 print(a,'/',b,'paired',len(d[b]),'different',len(mistakes))
 if mistakes:
  j=mistakes[0];print(d[a][j],d[b][j])
  return False
 return True
if len(sys.argv)>2 and sys.argv[2]=='active':
 for a,b in [('fixed','base'),('fixed768','t768'),('check','cross'),('checkown','own'),('check768','cross768'),('fastbase','base'),('fastcross','cross')]:
  if a in d and b in d:assert compare(a,b)
 for a in d:
  if a!='base' and 'base' in d:print(a,'changed traces',sum(d[a][k][2]!=d['base'][k][2] for k in d[a]))
 quit()
rng=random.Random(12)
for a,b in [(a,'base') for a in d]+[('fastcross','fastbase'),('fastcross','cross'),('cross768','t768'),('cross','own'),('cross','full'),('cross_2','cross'),('cross_2','base_2'),('cross','fixed'),('cross768','fixed768')]:
 if a not in d or b not in d: continue
 if not compare(a,b):raise ValueError('traces diverged')
 groups=sorted(set(k//2 for k,i in d[a]))
 for j in [1,3]:
  def nps(v,g):
   sel=[x for (k,i),x in d[v].items() if g is None or k//2==g]
   return 1e9*sum(x[0] for x in sel)/sum(x[j] for x in sel)
  r=[nps(a,g)/nps(b,g) for g in groups]
  q=quantiles(r,n=4,method='inclusive') if len(r)>1 else r*3
  boot=sorted(median(rng.choices(r,k=len(r))) for _ in range(5000))
  print(' wall' if j==1 else '  cpu',round(nps(a,None)), 'median %.4f IQR %.4f..%.4f bootstrap %.4f..%.4f break-even %.1f'%(median(r),q[0],q[2],boot[125],boot[-126],-320*log(median(r))))
