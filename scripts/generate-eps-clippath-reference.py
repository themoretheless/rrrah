#!/usr/bin/env python3
"""Independent test-only Ghostscript clipping-path pixel controls (authored CC0)."""
import hashlib, json, subprocess
from pathlib import Path
root=Path(__file__).resolve().parents[1]
rect='1 1 moveto 7 1 lineto 7 7 lineto 1 7 lineto closepath'
inner='3 3 moveto 5 3 lineto 5 5 lineto 3 5 lineto closepath'
reverse='3 3 moveto 3 5 lineto 5 5 lineto 5 3 lineto closepath'
cases=[
 ('initial','clippath fill'),
 ('replace_path','30 30 moveto 40 40 lineto clippath fill'),
 ('rectangle','1 2 5 4 rectclip clippath initclip fill'),
 ('chain','1 1 6 6 rectclip 3 0 5 4 rectclip clippath initclip fill'),
 ('disjoint','0 0 2 2 rectclip 6 6 2 2 rectclip clippath initclip fill'),
 ('empty','newpath clip clippath initclip fill'),
 ('open',rect.removesuffix(' closepath')+' clip clippath initclip fill'),
 ('evenodd_hole',rect+' '+inner+' eoclip clippath initclip eofill'),
 ('nonzero_overlap',rect+' '+inner+' clip clippath initclip fill'),
 ('nonzero_hole',rect+' '+reverse+' clip clippath initclip fill'),
 ('saved_clip','1 1 6 6 rectclip gsave 3 3 2 2 rectclip grestore clippath initclip fill'),
 ('initclip','1 1 2 2 rectclip initclip clippath fill'),
 ('repeated_clip','1 1 6 6 rectclip 1 1 6 6 rectclip clippath initclip fill'),
 ('translated','1 2 translate 0 0 5 4 rectclip clippath initclip fill'),
 ('negative_scale','8 8 translate -1 -1 scale 1 2 5 4 rectclip clippath initclip fill'),
 ('retraced','1 1 moveto 7 7 lineto 1 1 lineto clip clippath initclip fill'),
]
image='alpine:3.22.1'
meta=None;goldens={};out=[]
for name,code in cases:
 source=('%!PS-Adobe-3.0 EPSF-3.0\n%%BoundingBox: 0 0 8 8\n%%EndComments\n1 setgray 0 0 8 8 rectfill 0 1 0 setrgbcolor\n'+code+'\nshowpage\n%%EOF\n').encode()
 cmd=['docker','run','--rm','-i',image,'sh','-c','apk add --no-cache ghostscript >/tmp/install.log && gs --version >&2 && sha256sum /usr/bin/gs >&2 && gs -q -dSAFER -dBATCH -dNOPAUSE -sDEVICE=ppmraw -dGraphicsAlphaBits=1 -r72 -g8x8 -sOutputFile=%stdout -']
 r=subprocess.run(cmd,input=source,capture_output=True,check=True,timeout=120)
 lines=r.stderr.decode().splitlines()
 identity={'version':next(x for x in lines if x.startswith('10.')),'binary_sha256':next(x.split()[0] for x in lines if x.endswith('/usr/bin/gs'))}
 if meta is None:meta=identity
 assert meta==identity
 _,rgb=r.stdout.split(b'\n255\n',1);assert len(rgb)==192
 digest=hashlib.sha256(rgb).hexdigest();goldens[digest]=list(rgb)
 out.append({'name':name,'scope':'zero-area raster boundary diagnostic' if name=='retraced' else 'pixel control','source':code,'source_sha256':hashlib.sha256(source).hexdigest(),'rgb_sha256':digest})
 print(name,digest,flush=True)
report={'license':'CC0-1.0','reference':'Ghostscript test-only','generator_sha256':hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),'image_id':subprocess.check_output(['docker','image','inspect',image,'--format','{{.Id}}'],text=True).strip(),**meta,'width':8,'height':8,'pixel_rgb_by_sha256':goldens,'pixel_cases':out}
(root/'tests/fixtures/eps/clippath-ghostscript-reference.json').write_text(json.dumps(report,indent=2)+'\n')
