"""Check how the opponent view is recovered from one's own Full IDs, conditional on HM."""
import numpy as np,json,collections
from pathlib import Path
root=Path('../geometry/data')
perm=np.fromfile(root/'full.perm','<u4')
threshold=2*int.from_bytes((root/'full.threshold').read_bytes(),'little')
assert np.array_equal(np.sort(perm),np.arange(216720)) and threshold==208512
idx=np.argsort(perm)
own,cross=[json.load(open('logs/'+v+'.scores')) for v in ['own','cross']]
counts=collections.Counter()
for row,(line,sfen) in enumerate(zip(open('ids.jsonl'),open('test.sfen'),strict=True)):
 _,a,b=json.loads(line)
 a=perm[np.array(a[40:],int)-73305]
 b=perm[np.array(b[40:],int)-73305]
 board=sfen.split()[0]
 board=''.join('.'*int(x) if x.isdigit() else x for x in board if x not in '+/')
 assert len(board)==81
 k=8-board.index('K')%9
 o=board.index('k')%9
 d=(k>=5)^(o>=5)
 peer=a ^ np.where((a<threshold)&d,3,1)
 assert np.array_equal(np.sort(peer),np.sort(b))
 counts[d,'rows']+=len(a)
 counts[d,'positions']+=1
 counts[d,'zero']+=int(len(a)==0)
 counts[d,'equal_score']+=int(own[row]==cross[row])
 if np.array_equal(np.sort(a),np.sort(b)):
  assert own[row]==cross[row]
  counts[d,'equal_features']+=1
print(counts)
