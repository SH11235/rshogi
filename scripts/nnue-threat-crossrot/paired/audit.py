import json,sys,collections
from pathlib import Path
path,rounds,*variants=sys.argv[1:]
rounds=int(rounds)
assert rounds>0 and rounds%2==0 and len(variants)==len(set(variants))
n=len(Path('positions').read_text().splitlines())
rows=[json.loads(x) for x in open(path)]
assert len(rows)==n*rounds*len(variants)
orders=[];ref={}
if len(rows)>1 and rows[0][2]==rows[1][2]:
 grouped=collections.defaultdict(list)
 for k,v,i,nodes,wall,trace,cpu in rows:
  grouped[k,i].append(v)
  assert min(nodes,wall,cpu)>0 and ref.setdefault(i,(nodes,trace))==(nodes,trace)
 for k in range(rounds):
  for i in range(n):
   assert sorted(grouped[k,i])==sorted(variants)
   if k%2:assert grouped[k,i]==grouped[k-1,i][::-1]
 print("Complete per position, reverse order and final traces verified:",len(rows))
 quit()
for k in range(rounds):
 a=k*n*len(variants)
 chunk=rows[a:a+n*len(variants)]
 vs=[x[1] for x in chunk[::n]]
 assert sorted(vs)==sorted(variants)
 if k%2:assert vs==orders[-1][::-1]
 orders.append(vs)
 for j,(r,v,i,nodes,wall,trace,cpu) in enumerate(chunk):
  assert (r,v,i)==(k,vs[j//n],j%n) and min(nodes,wall,cpu)>0
  assert ref.setdefault(i,(nodes,trace))==(nodes,trace)
print('Complete, reverse order and final traces verified:',len(rows),'searches in',rounds//2,'pairs')
