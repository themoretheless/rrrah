"""Reproduce authored phase model, not CUDA execution. Compare stored mismatch counts."""
import random,json,pathlib
rng=random.Random(412);results=[]
for dim in range(5,12):
 n=dim*dim;bad=0
 for case in range(1000):
  values=[float(rng.randrange(-1000,1001)) for _ in range(n)];values[0]=0.;state=values.copy();k=2
  while k<=n:
   j=k>>1
   while j:
    for tid in range(n):
     other=tid^j
     if other>tid and other<n:
      ascending=(tid&k)==0
      if (ascending and state[tid]>state[other]) or (not ascending and state[tid]<state[other]):state[tid],state[other]=state[other],state[tid]
    j>>=1
   k<<=1
  ordered=sorted(values)
  median=lambda x:x[n//2] if n&1 else .5*(x[n//2-1]+x[n//2])
  bad+=any((v>median(state))!=(v>median(ordered)) for v in values)
 results.append(bad)
receipt=json.loads(pathlib.Path('docs/research/dedup-500/cuda412-median-model-controls-20261103-v1.json').read_text())
assert results==[r['hash_mismatches'] for r in receipt['controls']]
print(results)
