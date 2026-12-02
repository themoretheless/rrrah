import ctypes,pathlib,subprocess,random,json,hashlib
base=pathlib.Path(__file__).resolve().parent;src=base/'remaining-pinned/PHash/libpng-1419/zlib-1.2.5';runtime=pathlib.Path('.dedup-work/andrytino406-runtime-20261103/crc125').resolve();runtime.mkdir(exist_ok=True);rng=random.Random(40632)
lengths=[0,1,3,4,7,8,15,16,31,32,33]+[rng.randrange(2048) for _ in range(89)];corpus=[]
for n in lengths:
 data=bytes(rng.randrange(256) for _ in range(n));crc=0xffffffff
 for byte in data:
  crc^=byte
  for _ in range(8):crc=(crc>>1)^ (0xedb88320 if crc&1 else 0)
 corpus.append((data,crc^0xffffffff))
results=[]
for mode,flags in [('default',[]),('bytewise',['-DNOBYFOUR']),('dynamic',['-DDYNAMIC_CRC_TABLE'])]:
 out=runtime/('crc-'+mode+'.dylib');cmd=['clang','-std=gnu89','-shared','-fPIC','-Wno-deprecated-non-prototype','-Dfdopen=fdopen']+flags+['-I',str(src),str(src/'crc32.c'),'-o',str(out)];c=subprocess.run(cmd,capture_output=True,text=True,timeout=30);assert c.returncode==0,c.stderr
 lib=ctypes.CDLL(str(out));lib.crc32.argtypes=[ctypes.c_ulong,ctypes.c_void_p,ctypes.c_uint];lib.crc32.restype=ctypes.c_ulong;lib.crc32_combine64.argtypes=[ctypes.c_ulong,ctypes.c_ulong,ctypes.c_longlong];lib.crc32_combine64.restype=ctypes.c_ulong
 lib.get_crc_table()
 for data,expected in corpus:
  for offset in range(4):
   buf=ctypes.create_string_buffer(b'X'*offset+data);assert lib.crc32(0,ctypes.byref(buf,offset),len(data))==expected
  k=len(data)//2;a=ctypes.create_string_buffer(data[:k]);b=ctypes.create_string_buffer(data[k:]);ca=lib.crc32(0,a,k);cb=lib.crc32(0,b,len(data)-k);assert lib.crc32_combine64(ca,cb,len(data)-k)==expected
 assert lib.crc32_combine64(123,456,-1)==123
 results.append(dict(mode=mode,checksum_cases=400,combine_cases=100,negative_length_returns_first=True,compile_command=cmd))
p=base.parent.parent/'andrytino406-crc125-controls-20261103-v1.json';assert not p.exists();p.write_text(json.dumps(dict(results=results,source_sha256=hashlib.sha256((src/'crc32.c').read_bytes()).hexdigest(),harness_sha256=hashlib.sha256(pathlib.Path(__file__).read_bytes()).hexdigest(),scope='Original source; independent bitwise reflected CRC32 oracle, same100payloads at4pointer alignments in3builds. Dynamic table preinitialized single-threaded; no concurrent initialization or big-endian qualification.'),indent=2)+'\n');print('1500 checksum/combine comparisons passed;3negative controls')
