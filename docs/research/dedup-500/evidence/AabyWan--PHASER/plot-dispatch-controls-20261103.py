import ast,json,pathlib,hashlib,types
import numpy as np
p=pathlib.Path('docs/research/dedup-500/evidence/AabyWan--PHASER/remaining-pinned/phaser/plotting/_plotting.py')
class Axis:
 def __init__(self): self.thresholds=[]
 def plot(self,*args,**kwargs): return [types.SimpleNamespace(get_color=lambda:'black')]
 def axvline(self,value,**kwargs): self.thresholds.append(value)
 def set(self,**kwargs): pass
 def get_xticklabels(self): return []
 def legend(self,**kwargs): pass
ns={'np':np};exec(compile(ast.Module(body=[x for x in ast.parse(p.read_text()).body if isinstance(x,ast.FunctionDef) and x.name=='eer_ax'],type_ignores=[]),str(p),'exec'),ns)
observations=[]
for threshold in [None,0.0,0.5]:
 ax=Axis();ns['eer_ax'](np.array([0.,1.]),np.array([0.,1.]),np.array([1.,0.]),threshold=threshold,ax=ax);observations.append(dict(threshold=threshold,drawn_thresholds=ax.thresholds))
result=dict(source=str(p),sha256=hashlib.sha256(p.read_bytes()).hexdigest(),scope='Original eer_ax AST dispatch using authored axis adapter, actual NumPy arrays. Confirms truthiness guard suppresses valid zero threshold; no Matplotlib/Seaborn rendering or full plotting qualification.',observations=observations)
out=pathlib.Path('docs/research/dedup-500/phaser410-plot-dispatch-controls-20261103-v1.json')
with out.open('x') as f:json.dump(result,f,indent=2);f.write('\n')
print(json.dumps(result))
