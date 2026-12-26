# DenseConcat tail: hash + L1 + L2 + L3. Copy exactly the same active head to every width.
from pathlib import Path
import shutil
tail=16*(4+16*4+16*1536+64*4+64*32+4+160)
def read(name):
 with open('data/'+name+'.bin','rb') as f:
  f.seek(-tail,2)
  return f.read()
base=read('t512')
active=read('active')
assert active!=base and active[:68]==base[:68]
for tag,s in [('768','t768'),('full','full')]:
 assert read(s)==base
 dst='data/active'+tag+'.bin'
 shutil.copyfile('data/'+s+'.bin',dst)
 with open(dst,'r+b') as f:
  f.seek(-tail,2)
  f.write(active)
