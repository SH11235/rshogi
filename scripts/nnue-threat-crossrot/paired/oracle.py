"""Independent integer DenseConcat using tatara's IDs and generated model bytes."""
from bench import Engine,Path,json,sys
import numpy as np
def tables(tag,w):
 x=np.memmap('data/'+tag+'.bin',mode='r',dtype='u1')
 leb=b'COMPRESSED_LEB128'
 def block(start):
  assert bytes(x[start:start+len(leb)])==leb
  off=start+len(leb)
  n=int.from_bytes(x[off:off+4],'little')
  return x[off+4:off+4+n],off+4+n
 bias,p=block(bytes(x[:512]).index(leb))
 values,p=block(p)
 acc=0;shift=0;b=[]
 for raw in bias.tolist():
  acc|=(raw&127)<<shift;shift+=7
  if raw<128:
   b.append(acc-(1<<shift if raw&64 else 0));shift=acc=0
 assert len(b)==1536 and len(values)==73305*1536
 # Synthetic piece weights in [-12,12] are single-byte signed LEB128.
 t=x[p:p+216720*w].view('i1').reshape(-1,w)
 tail=x[p+216720*w:].reshape(16,-1)
 assert tail.shape[1]==4+64+16*1536+256+64*32+4+160
 return np.array(b),values.reshape(-1,1536),t,tail
def predict(arr,case,v):
 bias,p,t,tail=arr
 bucket,*views=case
 h=t.shape[1]//2
 piece=[];th=[]
 for view in views:
  assert max(view[:40])<73305<=min(view[40:],default=73305)
  f=p[view[:40]].astype('i4')
  piece.append(bias+((f^64)-64).sum(0))
  th.append(t[np.array(view[40:],dtype=int)-73305].sum(0).reshape(2,h))
 vals=[]
 for i in (0,1):
  z=piece[i].reshape(2,-1,h)
  z[:,0]+=th[i]
  for g in range(1,z.shape[1]):
   if v in ['base','t768','fastbase','fixed','fixed768']:continue
   own=v in ['own','checkown']
   z[0,g]+=th[i if own or g==2 else 1-i][0]
   z[1,g]+=np.roll(th[i if own else 1-i][1],-64*g)
  a,b=z.reshape(2,-1).clip(0,255)
  vals.append(a*b>>9)
 bucket=tail[bucket];idx=4
 def layer(q,out):
  nonlocal idx
  b=bucket[idx:idx+4*out].view('<i4');idx+=4*out
  W=bucket[idx:idx+out*len(q)].view('i1').reshape(out,-1);idx+=W.size
  return b+W@q
 def act(y):return np.r_[(y*y>>19).clip(0,127),(y>>6).clip(0,127)]
 a=layer(np.concatenate(vals),16)
 c=act(a)
 y=layer(np.r_[c,act(layer(c,64))],1)
 assert idx==len(bucket)
 return int((y[0]+a[14]-a[15])/14)
def run(v,e):
 tag,w=('activefull',1536) if v=='full' else (('active768',768) if '768' in v else ('active',512))
 arr=tables(tag,w)
 scores=[]
 cases=[json.loads(x) for x in open('ids.jsonl')]
 sf=Path('test.sfen').read_text().splitlines()
 assert len(sf)==len(cases)
 for i,(s,case) in enumerate(zip(sf,cases)):
  ref=predict(arr,case,v)
  e.send('position sfen '+s)
  lines=e.call('eval','info string SFEN:')
  actual=int(next(x for x in lines if 'Static eval:' in x).split()[-1])
  assert actual==ref,(v,i,actual,ref,s,case[0])
  scores.append(ref)
 print(v,len(scores),len(set(c[0] for c in cases)),'buckets matched',flush=True)
 Path('logs/'+v+'.scores').write_text(json.dumps(scores))
if __name__=='__main__':
 for v in sys.argv[1:]:
  e=Engine(v,True)
  try:run(v,e)
  finally:e.close()
