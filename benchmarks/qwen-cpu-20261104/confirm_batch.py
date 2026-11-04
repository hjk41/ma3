"""Repeat only batch throughput in a fresh cgroup after conversion/cache cleanup."""
import json
import os
import subprocess
import threading
import time
from pathlib import Path

import run_benchmark as b

BASE=Path(__file__).resolve().parent


def log(event,**values):
    value={'time':time.time(),'event':event,**values}
    with (BASE/'confirm-progress.jsonl').open('a') as f:f.write(json.dumps(value)+'\n')
    print(json.dumps(value),flush=True)


def cgroup():
    for line in Path('/proc/self/cgroup').read_text().splitlines():
        if line.startswith('0::'):
            return Path('/sys/fs/cgroup')/line.split('::',1)[1].lstrip('/')
    raise RuntimeError('No unified cgroup')


def main():
    original=json.loads((BASE/'summary.json').read_text())
    data=json.loads((BASE/'dataset.json').read_text())
    docs=data['documents']
    watch=threading.Thread(target=b.monitor,daemon=True);watch.start()
    outputs={}
    try:
        for mode in ['fp32','q8']:
            # No inference process is running when these owned artifacts are advised away.
            for filename in ['Qwen3-Embedding-0.6B-f16.gguf','Qwen3-Embedding-0.6B-f32.gguf','Qwen3-Embedding-0.6B-Q8_0.gguf']:
                with (BASE/filename).open('rb') as f:os.posix_fadvise(f.fileno(),0,0,os.POSIX_FADV_DONTNEED)
            args=original['results'][mode]['server_args']
            server_log=(BASE/f'confirm-server-{mode}.log').open('w')
            proc=subprocess.Popen(args,stdout=server_log,stderr=server_log)
            b.CURRENT.update(process=proc,mode=mode)
            log('start',mode=mode)
            try:
                for _ in range(240):
                    if proc.poll() is not None:raise RuntimeError('Server exited '+str(proc.returncode))
                    try:
                        if b.request('/health',timeout=1).get('status')=='ok':break
                    except OSError:time.sleep(.5)
                else:raise RuntimeError('Server timeout')
                for i in range(3):b.encode([d['text'] for d in docs[4*i:4*i+4]])
                elapsed=[];count=0;max_error=0.
                ref=json.loads((BASE/f'results-{mode}.json').read_text())['documents']
                for i in range(0,len(docs),4):
                    vectors,seconds,usage=b.encode([d['text'] for d in docs[i:i+4]])
                    elapsed.append(seconds);count+=usage.get('prompt_tokens',0)
                    for actual,expected in zip(vectors,ref[i:i+4]):
                        max_error=max(max_error,max(abs(x-y) for x,y in zip(actual,expected)))
                    if i%20==0:log('documents',mode=mode,completed=min(i+4,len(docs)))
                if max_error>1e-5:raise RuntimeError('Unexpected embedding mismatch between repeated runs')
                outputs[mode]={'documents':len(docs),'seconds':sum(elapsed),'texts_per_second':len(docs)/sum(elapsed),
                    'prompt_tokens':count,'tokens_per_second':count/sum(elapsed),'request_latency':b.summary(elapsed),
                    'memory':b.PEAKS.get(mode,{}),'max_abs_vector_difference_from_first_run':max_error}
                log('done',mode=mode,result=outputs[mode])
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    try:proc.wait(timeout=10)
                    except subprocess.TimeoutExpired:proc.kill();proc.wait()
                b.CURRENT.update(process=None,mode=None);server_log.close()
        cg=cgroup()
        outputs['cgroup']={name:(cg/name).read_text() for name in ['memory.events','memory.peak','cpu.stat']}
        outputs['conditions']={'order':['fp32','q8'],'warmup_batch4_requests':3,'fresh_cgroup':True,
                               'inactive_artifact_cache_released':True,'purpose':'Check batch throughput without conversion artifact cache pressure.'}
        (BASE/'batch-confirmation.json').write_text(json.dumps(outputs,indent=2)+'\n')
    finally:
        b.STOP.set();watch.join(timeout=5)
        (BASE/'confirm-monitor.json').write_text(json.dumps(b.SAMPLES)+'\n')
        log('finished',aborted=b.ABORT.is_set(),health=b.production_health())


if __name__=='__main__':main()
