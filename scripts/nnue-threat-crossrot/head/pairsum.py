import csv
from statistics import median,quantiles
from collections import defaultdict
d=defaultdict(dict)
for isa,k,m,t in csv.reader(open('pair.csv')):
    d[isa,m][k]=float(t)
for (isa,m),times in d.items():
    ratios=[t/d[isa,'wide'][k] for k,t in times.items()]
    q=quantiles(ratios,n=4,method='inclusive')
    print(isa,m,'%.3f ns (%d)'%(median(times.values()),len(times)),*[round(x,3) for x in q])
