"""Fresh processes & different pinning. Alternate per position. Duplicate controls."""
from bench import *
nodes,rounds=map(int,sys.argv[1:3])
names=sys.argv[3:]
assert rounds%2==0 and len(set(names))==len(names)
positions=Path('positions').read_text().splitlines()
rng=random.Random(int(os.getenv('ORDER_SEED','159')))
order=names.copy()
rng.shuffle(order)
print('CPU',cpu,'start',order,file=sys.stderr,flush=True)
engines={v:Engine(v.split('_')[0]) for v in order}
for v,e in engines.items():
 print('warm',v,e.search(positions[0],nodes),file=sys.stderr,flush=True)
for k in range(rounds//2):
 for i,pos in enumerate(positions):
  order=names.copy()
  rng.shuffle(order)
  for j in [0,1]:
   for v in order:
    print(json.dumps([2*k+j,v,i,*engines[v].search(pos,nodes)]),flush=True)
   order.reverse()
for e in engines.values():e.close()
