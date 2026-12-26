from seeds import HUFF,unpack
from pathlib import Path
import re
def pack(sfen):
 board,stm,h,ply=sfen.split()
 packed=0;k=0
 def put(x,l):
  nonlocal packed,k
  packed |= int(x)<<k;k+=l
 def encode(cell,hand=False):
  t='-PLNSBRG'.index(cell[-1].upper())
  p,l=HUFF[t]
  put(p>>int(hand),l-int(hand))
  if t:
   if t!=7:put(cell.startswith('+'),1)
   put(cell[-1].islower(),1)
 cells=['-']*81
 for y,rank in enumerate(board.split('/')):
  x=8
  for cell in re.findall(r'\+?[PLNSGBRKplnsgbrk]|[1-9]',rank):
   if cell.isdigit():x-=int(cell);continue
   cells[x*9+y]=cell;x-=1
  assert x==-1
 put(stm=='w',1);put(cells.index('K'),7);put(cells.index('k'),7)
 for cell in cells:
  if cell not in 'Kk':encode(cell)
 for n,ch in re.findall(r'(\d*)([PLNSGBRplnsgbr])',h):
  for _ in range(int(n or 1)):encode(ch,True)
 assert k==256
 out=packed.to_bytes(40,'little')
 assert unpack(out).split()[:3]==sfen.split()[:3]
 return out
 with open('cases.psv','wb') as w:
  for i in [2,4,6,7]:w.write(pack(Path('witness.txt').read_text().splitlines()[i]))
  for line in open('paths.tsv'):w.write(pack(line.split('\t')[4]))
