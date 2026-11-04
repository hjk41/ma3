from pathlib import Path
import subprocess, hashlib, json, tarfile, time
base=Path('/opt/ma3_bench/qwen-cpu-20261104')
items=[
('llama-b12080-bin-ubuntu-x64.tar.gz','https://github.com/ggml-org/llama.cpp/releases/download/b12080/llama-b12080-bin-ubuntu-x64.tar.gz','c7acad3fb4b1154c8cb1cc1d4d5659f7a32e0f224f4baacf1352896588c0858c'),
('Qwen3-Embedding-0.6B-Q8_0.gguf','https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/370f27d7550e0def9b39c1f16d3fbaa13aa67728/Qwen3-Embedding-0.6B-Q8_0.gguf','06507c7b42688469c4e7298b0a1e16deff06caf291cf0a5b278c308249c3e439'),
('Qwen3-Embedding-0.6B-f16.gguf','https://huggingface.co/Qwen/Qwen3-Embedding-0.6B-GGUF/resolve/370f27d7550e0def9b39c1f16d3fbaa13aa67728/Qwen3-Embedding-0.6B-f16.gguf','421a27e58d165478cc7acb984a688c2aa41404968b0203e7cd743ece44c54340')]
def digest(p):
 h=hashlib.sha256()
 with p.open('rb') as f:
  for chunk in iter(lambda:f.read(4*1024*1024),b''):h.update(chunk)
 return h.hexdigest()
with (base/'prepare.log').open('a',buffering=1) as log:
 for name,url,sha in items:
  p=base/name
  print(json.dumps({'stage':'download','name':name,'time':time.time()}),file=log)
  if not p.exists() or digest(p)!=sha:
   part=base/(name+'.part')
   subprocess.run(['curl','--fail','--location','--retry','3','--connect-timeout','20','--max-time','1200','--limit-rate','10M','--continue-at','-','--output',str(part),url],stdout=log,stderr=log,check=True)
   actual=digest(part)
   if actual!=sha:raise RuntimeError('SHA256 mismatch '+name)
   part.replace(p)
  print(json.dumps({'stage':'verified','name':name,'bytes':p.stat().st_size,'sha256':sha}),file=log)
 target=base/'llama'
 target.mkdir(exist_ok=True)
 with tarfile.open(base/items[0][0]) as t:
  for member in t.getmembers():
   dest=(target/member.name).resolve()
   if not dest.is_relative_to(target.resolve()):raise RuntimeError('invalid archive path')
  t.extractall(target,filter='data')
 print(json.dumps({'stage':'ready','files':[str(p.relative_to(base)) for p in target.rglob('*') if p.is_file() and p.name in ['llama-server','llama-quantize','llama','llama-embedding']]}),file=log)
 (base/'prepared.json').write_text(json.dumps({'items':items,'llama_tag':'b12080','model_revision':'370f27d7550e0def9b39c1f16d3fbaa13aa67728'}))
