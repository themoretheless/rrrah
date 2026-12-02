import ast, pathlib, os, json, hashlib, tempfile, types
from PIL import Image, ImageDraw, ImageEnhance, __version__ as pillow_version
from copy import deepcopy
from abc import ABC, abstractmethod
from typing import List, Tuple
src=pathlib.Path('docs/research/dedup-500/evidence/AabyWan--PHASER/remaining-pinned/phaser/transformers/_transforms.py')
ns=dict(os=os,pathlib=pathlib,Image=Image,ImageDraw=ImageDraw,ImageEnhance=ImageEnhance,deepcopy=deepcopy,ABC=ABC,abstractmethod=abstractmethod,List=List,Tuple=Tuple,__file__=str(src.resolve()))
exec(compile(ast.Module(body=[n for n in ast.parse(src.read_text()).body if isinstance(n,ast.ClassDef)],type_ignores=[]),str(src),'exec'),ns)
im=Image.new('RGB',(4,2));im.putdata([(20,40,60),(80,100,120),(140,160,180),(200,220,240)]*2);obj=types.SimpleNamespace(image=im,filename='owned.png')
brightness=ns['Enhance'](brightnessfactor=2).fit(obj);contrast=ns['Enhance'](contrastfactor=0).fit(obj)
with tempfile.TemporaryDirectory() as folder:
 static=pathlib.Path(folder)/'static.png';Image.new('RGB',(4,2),'white').save(static)
 default_blend=ns['Blend'](static_image=str(static)).fit(obj)
 lower_blend=ns['Blend'](static_image=str(static),direction='left-to-right').fit(obj)
 try: ns['Watermark'](watermark_path=str(static));watermark='unexpected success'
 except Exception as exc: watermark={'type':type(exc).__name__,'message':str(exc)}
 result=dict(source=str(src),sha256=hashlib.sha256(src.read_bytes()).hexdigest(),pillow_version=pillow_version,scope='Original class AST with actual Pillow and owned4x2 RGB/static images. No source/provider/model assets executed; not original pinned Pillow10 environment or full transform qualification.',brightness_only_unchanged=brightness.tobytes()==im.tobytes(),brightness_oracle_changes=ImageEnhance.Brightness(im).enhance(2).tobytes()!=im.tobytes(),contrast_only_unchanged=contrast.tobytes()==im.tobytes(),contrast_oracle_changes=ImageEnhance.Contrast(im).enhance(0).tobytes()!=im.tobytes(),blend_default_pixels=list(default_blend.getdata()),blend_lowercase_pixels=list(lower_blend.getdata()),blend_default_equals_lowercase=default_blend.tobytes()==lower_blend.tobytes(),watermark_custom_path=watermark)
 p=pathlib.Path('docs/research/dedup-500/phaser410-transform-controls-20261103-v1.json')
 with p.open('x') as f: json.dump(result,f,indent=2);f.write('\n')
 print(json.dumps(result,indent=2))
