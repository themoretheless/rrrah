import ctypes, pathlib, random, subprocess, json, hashlib
base=pathlib.Path(__file__).resolve().parent
src=base/'remaining-pinned/PHash/libpng-1419/zlib-1.2.5'
runtime=pathlib.Path('.dedup-work/andrytino406-runtime-20261103/adler125').resolve();runtime.mkdir(exist_ok=True)
rng=random.Random(406128)
lengths=[0,1,2,15,16,17,5551,5552,5553,11104,11105]+[rng.randrange(12000) for _ in range(89)]
results=[]
for divide in [True,False]:
 out=runtime/('adler-normal.dylib' if divide else 'adler-nodivide.dylib')
 cmd=['clang','-std=gnu89','-shared','-fPIC','-Wno-deprecated-non-prototype','-Dfdopen=fdopen','-I',str(src),str(src/'adler32.c'),'-o',str(out)]
 if not divide:cmd.insert(1,'-DNO_DIVIDE')
 c=subprocess.run(cmd,capture_output=True,text=True,timeout=30);assert c.returncode==0,c.stderr
 lib=ctypes.CDLL(str(out));lib.adler32.argtypes=[ctypes.c_ulong,ctypes.c_void_p,ctypes.c_uint];lib.adler32.restype=ctypes.c_ulong;lib.adler32_combine64.argtypes=[ctypes.c_ulong,ctypes.c_ulong,ctypes.c_longlong];lib.adler32_combine64.restype=ctypes.c_ulong
 for n in lengths:
  data=bytes(rng.randrange(256) for _ in range(n));a=1;b=0
  for v in data:a=(a+v)%65521;b=(b+a)%65521
  expected=(b<<16)|a;buf=ctypes.create_string_buffer(data);assert lib.adler32(1,buf,n)==expected
  k=n//2;l=ctypes.create_string_buffer(data[:k]);r=ctypes.create_string_buffer(data[k:]);left=lib.adler32(1,l,k);right=lib.adler32(1,r,n-k);assert lib.adler32_combine64(left,right,n-k)==expected
 negative=lib.adler32_combine64(1,1,-1)
 results.append(dict(no_divide=not divide,checksum_cases=len(lengths),combine_cases=len(lengths),negative_length_result=negative,compile_command=cmd))
receipt=base.parent.parent/'andrytino406-adler125-controls-20261103-v1.json'
assert not receipt.exists();receipt.write_text(json.dumps(dict(results=results,source_sha256=hashlib.sha256((src/'adler32.c').read_bytes()).hexdigest(),harness_sha256=hashlib.sha256(pathlib.Path(__file__).read_bytes()).hexdigest(),scope='Original adler32 source compiled unchanged, normal and NO_DIVIDE. Independent byte-at-a-time modular oracle, deterministic generated cases and boundaries. Not complete zlib suite or pHash qualification.'),indent=2)+'\n')
print(json.dumps(results))
