"""Summarise SFEN test positions and decode tatara's sample.psv without mutating either repository."""
import re,os
from pathlib import Path
from collections import Counter
root=Path(os.environ.get("WORKSPACE","../.."))
HUFF=[(0,1),(1,2),(3,4),(11,4),(7,4),(31,6),(63,6),(15,5)]
def unpack(buf):
 n=int.from_bytes(buf[:32],"little")
 cursor=0
 def read(k):
  nonlocal cursor,n
  ret=n%(1<<k);n>>=k;cursor+=k
  return ret
 def decode(hand=False):
  for t,(p,l) in enumerate(HUFF):
   if hand and t==0:continue
   l-=int(hand);p>>=int(hand)
   if n%(1<<l)==p:break
  else:raise ValueError
  read(l)
  if t==0:return "-"
  promoted=t!=7 and read(1)
  ch=" PLNSBRG"[t]
  if read(1):ch=ch.lower()
  if hand and promoted:return ""
  return ('+' if promoted else '')+ch
 turn=read(1);a=read(7);b=read(7)
 cells=['K' if s==a else ('k' if s==b else decode()) for s in range(81)]
 hand=Counter()
 while cursor<=253:hand[decode(True)]+=1
 sfen='/'.join(re.sub('-+',lambda m:str(len(m[0])),''.join(cells[x*9+y] for x in range(8,-1,-1))) for y in range(9))
 h=''.join((str(hand[t]) if hand[t]>1 else '')+t for t in 'RBGSNLPrbgsnlp' if hand[t])
 return f"{sfen} {'bw'[turn]} {h or '-'} 1"
def complete(s):
 board,stm,h,_=s.split()
 if board.count('K')!=1 or board.count('k')!=1:return False
 counts=Counter(board.upper())
 for n,c in re.findall(r'(\d*)([PLNSGBR])',h.upper()):counts[c]+=int(n or '1')
 if [counts[c] for c in 'PLNSGBR']!=[18,4,4,4,4,2,2]:return False
 files=set()
 for y,line in enumerate(board.split('/')):
  x=0
  for cell in re.findall(r'\+?[PLNSGBRKplnsgbrk]|[1-9]',line):
   if cell.isdigit():x+=int(cell);continue
   if cell in 'Pp':
    if (cell,x) in files:return False
    files.add((cell,x))
   if (y==0 and cell in 'PL') or (y==8 and cell in 'pl') or (y<2 and cell=='N') or (y>6 and cell=='n'):return False
   x+=1
  if x!=9:return False
 return True
def main():
 raw=(root/'tatara/crates/shogi-format/tests/data/sample.psv').read_bytes()
 sample=[unpack(raw[i:i+40]) for i in range(0,len(raw),40)]
 assert all(complete(s) for s in sample)
 print('sample',len(sample),len(set(sample)))
 regex=re.compile(r'(?<![A-Za-z0-9+/])((?:[1-9+plnsgrbkPLNSGRBK]+/){8}[1-9+plnsgrbkPLNSGRBK]+ [bw] (?:[0-9plnsgrbPLNSGRB]+|-) )[0-9]+')
 fixtures=set()
 for source in [root/'rshogi', root/'tatara']:
  for dir,dirs,files in os.walk(source):
   dirs[:]=[d for d in dirs if not d.startswith('.') and d not in ('target','node_modules')]
   for f in files:
    p=Path(dir)/f
    if p.suffix not in ['.md','.sfen','.rs','.txt','.py','.toml'] or p.stat().st_size>3*2**20:continue
    for candidate in regex.findall(p.read_text(errors='replace')):
     s=candidate+'1'
     if complete(s):fixtures.add(s)
 fixtures=sorted(fixtures-set(sample))
 print('fixtures',len(fixtures))
 Path('seeds.tsv').write_text(''.join(f'{label}\t{s}\n' for label,arr in [('sample',sample),('fixtures',fixtures)] for s in arr))
if __name__=='__main__':main()
