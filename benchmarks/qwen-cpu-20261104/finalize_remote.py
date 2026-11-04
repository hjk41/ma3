"""Collect artifacts and remove only this benchmark's large temporary float models."""
import hashlib
import json
import os
import shutil
import socket
import subprocess
import tarfile
import time
import urllib.request
from pathlib import Path

BASE=Path(__file__).resolve().parent
os.nice(15)
assert (BASE/'summary.json').exists() and (BASE/'batch-confirmation.json').exists()
for unit in ['ma3-qwen-benchmark-20261104','ma3-qwen-confirm-20261104',
             'ma3-siliconflow4b-bench-20261104','ma3-probe-tokenizer-20261104']:
    assert subprocess.run(['systemctl','is-active','--quiet',unit],capture_output=True).returncode!=0
for port in [18081,18082]:
    with socket.socket() as sock:assert sock.connect_ex(('127.0.0.1',port))!=0
prepared=json.loads((BASE/'prepared.json').read_text())
hashes={name:{'sha256':sha,'verified_by':'download verification'} for name,url,sha in prepared['items']}
p=BASE/'Qwen3-Embedding-0.6B-f32.gguf'
h=hashlib.sha256()
with p.open('rb') as f:
    for block in iter(lambda:f.read(4*1024*1024),b''):h.update(block)
hashes[p.name]={'sha256':h.hexdigest(),'bytes':p.stat().st_size,'source':'official F16 GGUF losslessly upcast to F32 by llama-quantize b12080'}
(BASE/'hashes.json').write_text(json.dumps(hashes,indent=2)+'\n')
health={}
active=Path('/opt/ma3_deploy/data/bluegreen/active_port').read_text().strip()
for name,url in [('loopback',f'http://127.0.0.1:{active}/healthz'),('public','https://ma3.io/healthz')]:
    start=time.perf_counter()
    with urllib.request.urlopen(url,timeout=15) as response:
        response.read();health[name]={'status':response.status,'ms':1000*(time.perf_counter()-start)}
pid=Path('/opt/ma3_deploy/ma3.pid').read_text().strip()
status={k:v.strip() for line in Path(f'/proc/{pid}/status').read_text().splitlines() for k,_,v in [line.partition(':')] if k in ['VmRSS','Threads']}
removed=[]
for name,size in [('Qwen3-Embedding-0.6B-f32.gguf',2389051584),('Qwen3-Embedding-0.6B-f16.gguf',1197629632)]:
    path=BASE/name
    assert path.is_file() and path.stat().st_size==size
    path.unlink();removed.append({'file':name,'bytes':size})
memory={k:int(v.split()[0])*1024 for line in Path('/proc/meminfo').read_text().splitlines() for k,_,v in [line.partition(':')] if k in ['MemTotal','MemAvailable','SwapTotal']}
state={'time':time.time(),'health':health,'benchmark_port_closed':True,'benchmark_services_stopped':True,
       'production_pid':int(pid),'production_status':status,'memory_bytes':memory,
       'removed_temporary_models':removed,'retained_q8_model_bytes':(BASE/'Qwen3-Embedding-0.6B-Q8_0.gguf').stat().st_size,
       'disk_free_GiB':shutil.disk_usage(BASE).free/2**30,
       'raw_vector_results_retained_remotely':['results-fp32.json','results-q8.json','siliconflow-results.json']}
(BASE/'final-state.json').write_text(json.dumps(state,indent=2)+'\n')
archive=BASE/'benchmark-artifacts.tar.gz'
with tarfile.open(archive,'w:gz',compresslevel=1) as tar:
    for path in sorted(BASE.iterdir()):
        if (path.is_file() and path.suffix in {'.json','.jsonl','.log','.py'}
                and path.name not in state['raw_vector_results_retained_remotely']):
            tar.add(path,arcname=path.name)
print(json.dumps({'final_state':state,'archive':str(archive),'archive_bytes':archive.stat().st_size}),flush=True)
