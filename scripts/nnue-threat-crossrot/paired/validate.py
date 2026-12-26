from oracle import *
import time
todo=sys.argv[1:]
while todo:
 ready=[x for x in todo if Path('bin/'+x).exists()]
 if not ready:time.sleep(8);continue
 time.sleep(2)
 v=ready[0];todo.remove(v)
 print('Testing',v,flush=True)
 e=Engine(v,True)
 try:
  run(v,e)
  with open('logs/'+v+'.active','w') as f:
   for i,pos in enumerate(Path('positions').read_text().splitlines()):
    print(json.dumps([0,v,i,*e.search(pos,5000)]),file=f)
  if v.startswith('check'):assert e.ok
 finally:e.close()
 print('Verified',v,flush=True)
