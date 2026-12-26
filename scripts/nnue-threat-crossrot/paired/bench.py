import os,sys,subprocess as sp,time,re,pathlib,json,statistics,random
from pathlib import Path
os.chdir(Path(__file__).resolve().parent)
os.environ['SYNTHETIC_ONLY']='1'
cpu=sorted(os.sched_getaffinity(0))[int(os.getenv('CPU_INDEX','-1'))]
class Engine:
 def __init__(self,v,active=False):
  self.v=v
  self.ok=False
  model='full' if v=='full' else ('t768' if '768' in v else ('active' if active else 't512'))
  if active:model='active'+('full' if v=='full' else '768' if '768' in v else '')
  self.p=sp.Popen(['bin/'+v],stdin=sp.PIPE,stdout=sp.PIPE,stderr=sp.STDOUT,text=True,bufsize=1,preexec_fn=lambda:os.sched_setaffinity(0,{cpu}))
  self.call('usi','usiok')
  for k,val in [('Threads',1),('USI_Hash',32),('FV_SCALE',14),('EvalFile',Path('data/'+model+'.bin').resolve())]:
   self.send(f'setoption name {k} value {val}')
  print(v,model,self.call('isready','readyok'),file=sys.stderr,flush=True)
 def send(self,cmd):print(cmd,file=self.p.stdin,flush=True)
 def call(self,cmd,end):
  self.send(cmd)
  out=[]
  for raw in self.p.stdout:
   line=raw.strip()
   if not line.startswith('option ') and re.search('error|failed|cannot load|panic|mismatch',line,re.I):raise ValueError(line)
   if 'LAB_OK' in line:self.ok=True
   out.append(line)
   if line.startswith(end):return out
  raise Exception(out[-12:])
 def search(self,pos,n):
  self.send('usinewgame')
  self.send(pos)
  self.call('isready','readyok')
  # Linux MAKE_PROCESS_CPUCLOCK(pid, CPUCLOCK_SCHED) includes worker threads
  clk=((~self.p.pid)<<3)|2
  t0=time.clock_gettime_ns(clk)
  t=time.monotonic_ns()
  lines=self.call('go nodes '+str(n),'bestmove')
  dt=time.monotonic_ns()-t
  cpu_ns=time.clock_gettime_ns(clk)-t0
  info=next(x for x in reversed(lines) if ' nodes ' in x and ' score ' in x)
  nodes=int(re.search(r' nodes (\d+)',info)[1])
  trace=re.sub(r' (time|nps|hashfull|tbhits) \d+','',info)+' '+lines[-1]
  return nodes,dt,trace,cpu_ns
 def close(self):
  self.send('quit');assert self.p.wait(10)==0
if __name__=='__main__':
 n,r=map(int,sys.argv[1:3]);variants=sys.argv[3:]
 positions=Path('positions').read_text().splitlines()
 engines={v:Engine(v,r==0) for v in variants}
 for v,e in engines.items():
  print(v,e.search(positions[0],3000),file=sys.stderr,flush=True)
  if v.startswith('check'):assert e.ok
 rand=random.Random(int(os.getenv('ORDER_SEED','747')))
 for k in range(max(1,r)):
  order=list(engines)
  if k%2==0:rand.shuffle(order);prior=order
  else:order=prior[::-1]
  for v in order:
   for i,pos in enumerate(positions):
    nodes,dt,trace,cpu_ns=engines[v].search(pos,n)
    print(json.dumps([k,v,i,nodes,dt,trace,cpu_ns]),flush=True)
 for e in engines.values():e.close()
