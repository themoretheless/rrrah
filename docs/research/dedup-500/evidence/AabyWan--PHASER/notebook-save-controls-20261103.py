import ast,pathlib,os,tempfile,json,hashlib,types,logging
import numpy as np,pandas as pd
from scipy.spatial import distance as dist
from scipy.spatial.distance import cdist,pdist
from sklearn.preprocessing import LabelEncoder
from joblib import dump,load
from typing import Callable
from itertools import combinations
base=pathlib.Path('docs/research/dedup-500/evidence/AabyWan--PHASER/remaining-pinned').resolve()
np_compat=types.SimpleNamespace(**{k:getattr(np,k) for k in dir(np)});np_compat.row_stack=np.vstack
ns=dict(np=np_compat,pd=pd,dist=dist,cdist=cdist,pdist=pdist,LabelEncoder=LabelEncoder,dump=dump,load=load,Callable=Callable,combinations=combinations,logging=logging,DISTANCE_METRICS=[],tqdm=lambda x,**k:x,os=os)
for rel,names in [('phaser/similarities/_helpers.py',{'find_inter_samplesize','validate_metrics','IntraDistance','InterDistance'}),('notebooksupport.py',{'calculate_distances'})]:
 p=base/rel;tree=ast.parse(p.read_text());exec(compile(ast.Module(body=[n for n in tree.body if isinstance(n,(ast.FunctionDef,ast.ClassDef)) and n.name in names],type_ignores=[]),str(p),'exec'),ns)
rows=[]
for ident in range(6):
 for transform in range(2):rows.append(dict(filename=ident,transformation=transform,h=np.array([1,ident%2,transform,1])))
le={k:LabelEncoder().fit(v) for k,v in {'a':['h'],'t':['orig','transform'],'f':list(range(6))}.items()}
with tempfile.TemporaryDirectory() as folder:
 prev=os.getcwd();os.chdir(folder)
 try:
  pathlib.Path('LabelEncoders.bz2').write_bytes(b'owned sentinel')
  output=ns['calculate_distances']({'ham':'hamming'},hash_dataframe=pd.DataFrame(rows),label_encodings=le,progress_report=False,remove_bad_hash=False,save_to_disk=False)
  result=dict(scope='Original calculate_distances and distance-helper AST, real joblib/pandas/scipy/sklearn with NumPy row_stack alias and progress adapter. Owned temporary working directory only. Not full framework/pinned environment.',save_to_disk=False,files=sorted(p.name for p in pathlib.Path('.').iterdir()),existing_label_file_replaced=pathlib.Path('LabelEncoders.bz2').read_bytes()!=b'owned sentinel',saved_label_keys=sorted(load('LabelEncoders.bz2')),result_rows=len(output),source_sha256={rel:hashlib.sha256((base/rel).read_bytes()).hexdigest() for rel in ['notebooksupport.py','phaser/similarities/_helpers.py']})
 finally:os.chdir(prev)
out=pathlib.Path('docs/research/dedup-500/phaser410-notebook-save-controls-20261103-v1.json')
with out.open('x') as f:json.dump(result,f,indent=2);f.write('\n')
print(json.dumps(result))
