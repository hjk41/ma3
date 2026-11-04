"""SiliconFlow 4B comparison, with credential supplied only over stdin."""
import http.client
import json
import math
import random
import resource
import sys
import threading
import time
from pathlib import Path

import run_benchmark as b

BASE=Path(__file__).resolve().parent
MODEL='Qwen/Qwen3-Embedding-4B'


def log(event,**values):
    value={'time':time.time(),'event':event,**values}
    with (BASE/'siliconflow-progress.jsonl').open('a') as f:f.write(json.dumps(value)+'\n')
    print(json.dumps(value),flush=True)


def main():
    credential=json.load(sys.stdin)['api_key']
    conn=None;calls=0;total_tokens=0;retries=0
    data=json.loads((BASE/'dataset.json').read_text())
    def encode(texts):
        nonlocal conn,calls,total_tokens,retries
        payload=json.dumps({'model':MODEL,'input':texts,'encoding_format':'float','dimensions':2560}).encode()
        started=time.perf_counter()
        for attempt in range(4):
            try:
                if conn is None:conn=http.client.HTTPSConnection('api.siliconflow.cn',timeout=60)
                conn.request('POST','/v1/embeddings',body=payload,headers={'Authorization':'Bearer '+credential,'Content-Type':'application/json'})
                response=conn.getresponse();raw=response.read();calls+=1
                if response.status!=200:
                    if response.status in [429,500,502,503,504] and attempt<3:
                        retries+=1;conn.close();conn=None;time.sleep(2**attempt);continue
                    raise RuntimeError('SiliconFlow HTTP '+str(response.status))
                obj=json.loads(raw);elapsed=time.perf_counter()-started
                vectors=[row['embedding'] for row in sorted(obj['data'],key=lambda x:x['index'])]
                if len(vectors)!=len(texts) or any(len(v)!=2560 for v in vectors):raise ValueError('Unexpected vector shape')
                for i,v in enumerate(vectors):
                    norm=math.sqrt(sum(x*x for x in v))
                    if not norm>0 or not all(math.isfinite(x) for x in v):raise ValueError('Invalid vector')
                    vectors[i]=[x/norm for x in v]
                usage=obj.get('usage',{});total_tokens+=usage.get('total_tokens',usage.get('prompt_tokens',0))
                return vectors,elapsed,usage
            except (OSError,http.client.HTTPException):
                if conn:conn.close()
                conn=None
                if attempt==3:raise RuntimeError('SiliconFlow network failure after four attempts') from None
                retries+=1;time.sleep(2**attempt)
        raise RuntimeError('No response')
    watch=threading.Thread(target=b.monitor,daemon=True);watch.start()
    try:
        log('start',model=MODEL,dimensions=2560,origin='ma3.io production host')
        for q in data['queries'][:3]:encode([f"Instruct: {b.INSTRUCTION}\nQuery: {q['text']}"])
        docs=[];batch_times=[];doc_tokens=0
        for i in range(0,len(data['documents']),4):
            vs,elapsed,usage=encode([d['text'] for d in data['documents'][i:i+4]])
            docs.extend(vs);batch_times.append(elapsed);doc_tokens+=usage.get('prompt_tokens',0)
            if i%20==0:log('documents',completed=min(i+4,len(data['documents'])))
        query_vectors=[None]*len(data['queries']);measurements=[]
        order=list(range(len(data['queries'])));random.Random(data['seed']).shuffle(order)
        for pos,i in enumerate(order):
            q=data['queries'][i]
            vs,elapsed,usage=encode([f"Instruct: {b.INSTRUCTION}\nQuery: {q['text']}"])
            query_vectors[i]=vs[0]
            measurements.append({'id':q['id'],'lang':q['lang'],'seconds':elapsed,'prompt_tokens':usage.get('prompt_tokens')})
            if (pos+1)%20==0:log('queries',completed=pos+1,total=len(order))
        probes={}
        p=BASE/'length-probe-texts.json'
        if p.exists():
            for size,text in json.loads(p.read_text()).items():
                encode([text]);times=[];tokens=None
                for _ in range(8):
                    _,elapsed,usage=encode([text]);times.append(elapsed);tokens=usage.get('prompt_tokens')
                probes[size]={'actual_tokens_provider':tokens,**b.summary(times)}
                log('length_probe',length=size,result=probes[size])
        result={'model':MODEL,'provider':'SiliconFlow','origin':'ma3.io production host','dimensions':2560,
                'connection':'HTTPS keep-alive, one sequential request at a time; includes network, provider queue and JSON parsing',
                'latency':{'all':b.summary([m['seconds'] for m in measurements])},'measurements':measurements,
                'document_batch4':{'documents':len(docs),'seconds':sum(batch_times),'texts_per_second':len(docs)/sum(batch_times),
                  'prompt_tokens':doc_tokens,'request_latency':b.summary(batch_times)},'length_probes':probes,
                'requests_including_warmup_and_retries':calls,'billed_tokens_reported_by_api_including_warmup':total_tokens,
                'retries':retries,'client_peak_RSS_bytes':resource.getrusage(resource.RUSAGE_SELF).ru_maxrss*1024,
                'documents':docs,'queries':query_vectors}
        for lang in ['zh','en','mixed']:
            result['latency'][lang]=b.summary([m['seconds'] for m in measurements if m['lang']==lang])
        b.save('siliconflow-results.json',result)
        metrics,_,rows=b.evaluate(result,data)
        reduced={name:[[x/math.sqrt(sum(y*y for y in v[:1024])) for x in v[:1024]] for v in result[name]] for name in ['documents','queries']}
        small_metrics,_,small_rows=b.evaluate(reduced,data)
        compact={k:v for k,v in result.items() if k not in ['documents','queries','measurements']}
        compact['retrieval_2560']=metrics;compact['retrieval_1024_offline_mrl']=small_metrics
        compact['limitations']=['Same agent-authored synthetic proxy, not production queries or MTEB.',
          'Cloud API latency includes network and provider queue; not pure model compute.',
          '2560 output dimensions versus local 1024; also evaluate 1024 by offline MRL truncation and L2 normalization.',
          'Provider model precision and hardware were not disclosed or controlled.']
        b.save('siliconflow-summary.json',compact)
        b.save('siliconflow-retrieval-details.json',{'full_2560':rows,'offline_1024':small_rows})
        log('complete',latency=result['latency'],retrieval_2560=metrics,retrieval_1024=small_metrics,tokens=total_tokens,retries=retries)
    except Exception as exc:
        log('error',type=type(exc).__name__,message=str(exc).replace(credential,'[REDACTED]')[:300])
        raise SystemExit(1) from None
    finally:
        if conn:conn.close()
        b.STOP.set();watch.join(timeout=5)
        b.save('siliconflow-monitor.json',b.SAMPLES)
        log('finished',production_health=b.production_health())


if __name__=='__main__':main()
