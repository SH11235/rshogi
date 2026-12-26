from collections import Counter,defaultdict
from math import factorial,log2,ceil
from statistics import mean
from pathlib import Path
import csv
def parse():
 groups=defaultdict(list)
 for setname,seed,mode,ply,sfen,move,cells,e,de,d4 in csv.reader(open("paths.tsv"),delimiter='\t'):
  state=[tuple(map(int,c.split('.'))) for c in cells.split(',') if c]
  row=(state,int(e),int(de),int(d4),sfen,move)
  if int(ply)==0 and int(mode)==0:groups[setname].append([row])
  key=['uniform','tactical'][int(mode)]
  if int(ply)==0:groups[key].append([])
  groups[key][-1].append(row)
 return groups
def project(data,mode):
 rows=Counter(); groups=defaultdict(list)
 for sq,owner,t,atk,cap in data:
  zone=(sq%9 if owner==0 else 8-sq%9)//3
  block={'base':None,'owner':owner,'zone':(owner,zone),'pawn':sq if t==9 else None,'exposed':sq if atk else None,'exact':sq}[mode]
  groups[block].append((t,cap))
  if block!=None and t!=7:rows[owner,t,block]+=1
 # a token representing a promoted Pawn at sq can be missing for every non-pawn. exposed only depends on geometry.
 ambiguity=0;bits=0;caps=0
 for cells in groups.values():
  cnt=Counter(t for t,cap in cells)
  bits+=log2(factorial(len(cells)))-sum(log2(factorial(k)) for k in cnt.values())
  k=sum(cap for _,cap in cells);caps+=k
  if len(cnt)>1:ambiguity+=k
 return rows,bits,ambiguity,caps
def delta(a,b):return (a-b).total()+(b-a).total()
def percentile(x,k=0.95):return sorted(x)[ceil(len(x)*k)-1]
def stats(collection,mode):
 active=[];bits=[];caps=amb=0;d1=[];d4=[];edges=[];e1=[];e4=[]
 for path in collection:
  mem=[]
  for ply,(cells,e,d,f,_,_) in enumerate(path):
   r,b,u,c=project(cells,mode)
   if ply>0 or len(path)==1:
    active.append(r.total());bits.append(b);caps+=c;amb+=u;edges.append(e)
   if ply>0:d1.append(delta(mem[-1],r));e1.append(d)
   if ply>=4:d4.append(delta(mem[-4],r));e4.append(f)
   mem.append(r)
 assert not d1 or mode!='exact' or max(d1)<=3
 def avg(l):return f'{mean(l):.4f}' if l else '–'
 def frac(l):return f'{100*sum(x>0 for x in l)/len(l):.2f}%' if l else '–'
 def tails(l):return f'{percentile(l)}/{percentile(l,0.99)}/{max(l)}' if l else '–'
 print('',mode,len(active),avg(active),max(active),avg(bits),frac(bits),f'{amb}/{caps}',avg(d1),frac(d1),tails(d1),avg(d4),'',sep=' | ')
 if mode=='exact':
  print('', 'edge',len(edges),avg(edges),max(edges),'–','–','–',avg(e1),frac(e1),tails(e1),avg(e4),'',sep=' | ')
if __name__=='__main__':
 for name,paths in parse().items():
  print('###',name+'\n')
  print('| variant | n | active | max | log2 Ω | Ω>1 | ambiguous / targets | Δ1 | Δ1>0 | p95/p99/max | Δ4 |')
  print('|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|')
  for mode in ['base','owner','zone','pawn','exposed','exact']:stats(paths,mode)
  print()
