import csv
from statistics import median, quantiles
from collections import defaultdict
import sys
D=defaultdict(dict)
sums=defaultdict(set)
for fname in sys.argv[1:] or ['avx2.csv','vnni.csv']:
    for row in csv.DictReader(open(fname)):
        getter=lambda *k:tuple(row[i] for i in k)
        key=getter('isa','ft','cache','part')
        D[key][row['variant'],row['round']]=float(row['ns'])
        sums[getter('ft','cache','part','variant','n')].add(row['checksum'])
assert all(len(v)==1 for v in sums.values()),sums
print('checksum一致',len(sums))
for key,col in sorted(D.items()):
    modes=sorted(set(m for m,r in col))
    rounds=sorted(set(r for m,r in col))
    base='partial' if key[-1]=='forward' else 'wide'
    print(' '.join(key),len(rounds),'rounds','vs',base)
    for m in modes:
        t=[col[m,r] for r in rounds]
        ratio=[col[m,r]/col[base,r] for r in rounds]
        a,b,c=quantiles(ratio,n=4,method='inclusive')
        print(f'{m:8} {median(t):7.1f} ns  {b:.3f} ({a:.3f}..{c:.3f})')
