import ast, json, pathlib, hashlib, types, logging
import numpy as np, pandas as pd
from scipy.spatial import distance as dist
from scipy.spatial.distance import cdist,pdist
from typing import Callable
from itertools import combinations
src=pathlib.Path('docs/research/dedup-500/evidence/AabyWan--PHASER/remaining-pinned/phaser/similarities/_helpers.py')
tree=ast.parse(src.read_text()); names={'validate_metrics','IntraDistance','InterDistance','find_inter_samplesize'}
proxy=types.SimpleNamespace(**{n:getattr(np,n) for n in dir(np)});proxy.row_stack=np.vstack
ns=dict(np=proxy,pd=pd,dist=dist,cdist=cdist,pdist=pdist,Callable=Callable,combinations=combinations,logging=logging,DISTANCE_METRICS=[],tqdm=lambda x,**k:x)
exec(compile(ast.Module(body=[n for n in tree.body if isinstance(n,(ast.FunctionDef,ast.ClassDef)) and n.name in names],type_ignores=[]),str(src),'exec'),ns)
class Labels:
 def __init__(self,values): self.classes_=np.array(values)
 def transform(self,values): return np.array([list(self.classes_).index(v) for v in values])
 def inverse_transform(self,values): return self.classes_[values]
le={'a':Labels(['h']),'m':Labels(['ham']),'t':Labels(['orig','transform'])}
def run(order):
 rows=[]
 for ident in order:
  rows += [dict(filename=ident,transformation=0,h=np.array([0,0])),dict(filename=ident,transformation=1,h=np.array([1,1]) if ident==2 else np.array([0,0]))]
 return ns['IntraDistance']({'ham':'hamming'},le).fit(pd.DataFrame(rows)).to_dict('records')
result={'source':str(src),'sha256':hashlib.sha256(src.read_bytes()).hexdigest(),'scope':'Original AST IntraDistance and helpers, actual pandas/scipy; NumPy row_stack compatibility alias to vstack; minimal authored label encoder and progress adapters. No full framework or pinned environment qualification.','versions':{'numpy':np.__version__,'pandas':pd.__version__},'expected_similarity_by_file':{'1':1.0,'2':0.0},'ascending_input':run([1,2]),'descending_input':run([2,1])}
for key in ['ascending_input','descending_input']: print(key,result[key])
p=pathlib.Path('docs/research/dedup-500/phaser410-group-controls-20261103-v1.json')
with p.open('x') as f: json.dump(result,f,indent=2);f.write('\n')
