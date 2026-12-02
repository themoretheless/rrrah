import ast,pathlib,types,json,hashlib
from PIL import Image,ImageDraw
from copy import deepcopy
from abc import ABC,abstractmethod
from typing import Tuple
p=pathlib.Path('docs/research/dedup-500/evidence/AabyWan--PHASER/remaining-pinned/phaser/transformers/_transforms.py')
ns=dict(Image=Image,ImageDraw=ImageDraw,deepcopy=deepcopy,ABC=ABC,abstractmethod=abstractmethod,Tuple=Tuple)
exec(compile(ast.Module(body=[n for n in ast.parse(p.read_text()).body if isinstance(n,ast.ClassDef) and n.name in {'Transformer','Border'}],type_ignores=[]),str(p),'exec'),ns)
rows=[]
for fraction in [.5,1.,1.5]:
 t=ns['Border'](border_width_fraction=fraction);im=t.fit(types.SimpleNamespace(image=Image.new('RGB',(400,400),'black'),filename='owned.png'));width=next(y for y in range(200) if im.getpixel((200,y))==(0,0,0));rows.append(dict(percent_argument=fraction,expected_width_per_documented_percent=int(400*fraction/100),actual_width=width))
d=dict(source=str(p),sha256=hashlib.sha256(p.read_bytes()).hexdigest(),scope='Original Border AST and real Pillow on authored400x400 black RGB. Fraction documented as percentage.0.5 should select2px but int(fraction) guard retains default10px;1/1.5 controls pass. No full framework or native equivalence claim.',observations=rows)
out=pathlib.Path('docs/research/dedup-500/phaser410-border-controls-20261103-v1.json')
with out.open('x') as f:json.dump(d,f,indent=2);f.write('\n')
print(json.dumps(d))
