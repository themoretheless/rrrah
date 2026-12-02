import imgdd as dd, tempfile, json, pathlib, shutil, sys
results={"module_file":dd.__file__,"python":sys.version}
with tempfile.TemporaryDirectory(prefix="rrrah-imgdd-python-") as tmp:
 root=pathlib.Path(tmp)
 (root/"invalid.jpg").write_bytes(b"not an image")
 results["invalid_image_result"]=dd.hash(str(root))
 for param in ["algo","filter"]:
  try:dd.hash(str(root),**{param:"unsupported"})
  except BaseException as error:results[param+"_error"]={"class":type(error).__name__,"is_Exception":isinstance(error,Exception),"message":str(error)}
 (root/"invalid.jpg").unlink()
 for p in sorted((pathlib.Path(sys.argv[1])/"imgs/test/apple_pie").glob("*.jpg")):
  shutil.copyfile(p,root/p.name)
 results["sort_runs"]=[]
 for _ in range(3):
  values=dd.hash(str(root),sort=True);numeric=[int(v,16)for v in values.values()];results["sort_runs"].append({"count":len(numeric),"nondecreasing":numeric==sorted(numeric),"hashes":numeric})
print(json.dumps(results))
