import json,subprocess,time,urllib.request
from pathlib import Path
b=Path('/opt/ma3_bench/qwen-cpu-20261104');exe=next((b/'llama').rglob('llama-server'))
log=(b/'probe-tokenizer.log').open('w')
p=subprocess.Popen([str(exe),'-m',str(b/'Qwen3-Embedding-0.6B-Q8_0.gguf'),'--embedding','--pooling','last','--no-warmup','--host','127.0.0.1','--port','18082','-t','1','-tb','1','-np','1','-c','1024','-b','1024','-ub','1024','-ngl','0','--no-webui'],stdout=log,stderr=log)
def req(path,body=None):
 r=urllib.request.Request('http://127.0.0.1:18082'+path,data=None if body is None else json.dumps(body).encode(),headers={'Content-Type':'application/json'})
 with urllib.request.urlopen(r,timeout=3) as response:return json.load(response)
try:
 for _ in range(120):
  if p.poll() is not None:raise RuntimeError('Tokenizer server exited')
  try:
   if req('/health').get('status')=='ok':break
  except OSError:time.sleep(.25)
 else:raise RuntimeError('Tokenizer timeout')
 base='Instruct: Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.\nQuery: '+('排查数据库连接失败、代理超时和模型内存不足。 Check configuration, credentials, memory limits and service connectivity. '*100)
 ts=req('/tokenize',{'content':base,'add_special':False})['tokens']
 probes={str(n):req('/detokenize',{'tokens':ts[:n]})['content'] for n in [128,256,512]}
 (b/'length-probe-texts.json').write_text(json.dumps(probes,ensure_ascii=False,indent=2))
 print(json.dumps({'saved_probe_lengths':list(probes)}),flush=True)
finally:
 p.terminate()
 try:p.wait(timeout=5)
 except subprocess.TimeoutExpired:p.kill();p.wait()
 log.close()
