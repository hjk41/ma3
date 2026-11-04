"""Summarize measured values without conflating synthetic quality with production."""
import json
import math
import statistics
from pathlib import Path

BASE=Path(__file__).resolve().parent


def percentile(values,p):
    values=sorted(values)
    x=(len(values)-1)*p
    low,high=math.floor(x),math.ceil(x)
    return values[low]+(values[high]-values[low])*(x-low)


def main():
    summary=json.loads((BASE/'summary.json').read_text())
    monitor=json.loads((BASE/'monitor.json').read_text())
    fp,q8=summary['results']['fp32'],summary['results']['q8']
    confirmation_path=BASE/'batch-confirmation.json'
    confirmation=json.loads(confirmation_path.read_text()) if confirmation_path.exists() else None
    if (BASE/'confirm-monitor.json').exists():
        monitor+=json.loads((BASE/'confirm-monitor.json').read_text())
    cloud_path=BASE/'siliconflow-summary.json'
    cloud=json.loads(cloud_path.read_text()) if cloud_path.exists() else None
    if (BASE/'siliconflow-monitor.json').exists():
        monitor+=json.loads((BASE/'siliconflow-monitor.json').read_text())
    flash_path=BASE/'aliyun-flash-summary.json'
    flash=json.loads(flash_path.read_text()) if flash_path.exists() else None
    if (BASE/'aliyun-flash-monitor.json').exists():
        monitor+=json.loads((BASE/'aliyun-flash-monitor.json').read_text())
    native_path=BASE/'aliyun-native-summary.json'
    native=json.loads(native_path.read_text()) if native_path.exists() else None
    if (BASE/'aliyun-native-monitor.json').exists():
        monitor+=json.loads((BASE/'aliyun-native-monitor.json').read_text())
    fp_batch=confirmation['fp32'] if confirmation else fp['document_batch4']
    q8_batch=confirmation['q8'] if confirmation else q8['document_batch4']
    health=[s['production_health'] for s in monitor if 'production_health' in s]
    output={
        'conditions':{'backend':'llama.cpp b12080; official Qwen3-Embedding-0.6B GGUF revision 370f27d7550e0def9b39c1f16d3fbaa13aa67728',
                      'threads':1,'cpu_affinity':summary['metadata']['cpu_affinity'],
                      'documents':summary['metadata']['documents'],'queries':summary['metadata']['queries'],
                      'pooling':'last','normalization':'L2','embedding_dimensions':1024,
                      'context_per_sequence':1024,'document_batch_size':4,
                      'query_instruction':'Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution.'},
        'fp32':{'warm_query_latency':fp['latency'],'batch4':fp_batch,
                 'length_probes':fp['length_probes'],'model_file_GiB':fp['model_bytes']/2**30,
                 'peak_RSS_GiB':fp['memory']['VmHWM_bytes']/2**30,
                 'peak_PSS_GiB':fp['memory']['Pss_bytes']/2**30,'retrieval':summary['retrieval']['fp32']},
        'q8':{'warm_query_latency':q8['latency'],'batch4':q8_batch,
               'length_probes':q8['length_probes'],'model_file_GiB':q8['model_bytes']/2**30,
               'peak_RSS_GiB':q8['memory']['VmHWM_bytes']/2**30,
               'peak_PSS_GiB':q8['memory']['Pss_bytes']/2**30,'retrieval':summary['retrieval']['q8']},
        'comparison':{'query_p50_speedup':fp['latency']['all']['p50_ms']/q8['latency']['all']['p50_ms'],
                      'query_p95_speedup':fp['latency']['all']['p95_ms']/q8['latency']['all']['p95_ms'],
                      'document_batch4_throughput_speedup':q8_batch['texts_per_second']/fp_batch['texts_per_second'],
                      'RSS_reduction_fraction':1-q8['memory']['VmHWM_bytes']/fp['memory']['VmHWM_bytes'],
                      'vector_and_ranking_agreement':summary['agreement']},
        'production_monitor':{'health_samples':len(health),'health_failures':sum(not x['ok'] for x in health),
                              'health_p50_ms':statistics.median(x['ms'] for x in health),
                              'health_p95_ms':percentile([x['ms'] for x in health],.95),
                              'health_max_ms':max(x['ms'] for x in health),
                              'minimum_available_GiB':min(x['available_bytes'] for x in monitor)/2**30},
        'limitations':summary['limitations'],
        'batch_measurement_source':'fresh-cgroup reverse-order confirmation' if confirmation else 'initial run',
        'batch_confirmation_cgroup':confirmation['cgroup'] if confirmation else None,
    }
    if cloud:
        output['siliconflow_4b']=cloud
        output['comparison']['q8_vs_cloud_query_p50_ratio']=q8['latency']['all']['p50_ms']/cloud['latency']['all']['p50_ms']
        output['comparison']['q8_vs_cloud_query_p95_ratio']=q8['latency']['all']['p95_ms']/cloud['latency']['all']['p95_ms']
        output['limitations']+=cloud['limitations']
    if flash:
        output['aliyun_flash']=flash
        output['comparison']['q8_vs_flash_query_p50_ratio']=q8['latency']['all']['p50_ms']/flash['latency']['all']['p50_ms']
        output['comparison']['q8_vs_flash_query_p95_ratio']=q8['latency']['all']['p95_ms']/flash['latency']['all']['p95_ms']
        output['limitations']+=flash['limitations']
    if native:
        output['aliyun_flash_recommended_query_parameters']=native
        output['comparison']['q8_vs_flash_recommended_query_p50_ratio']=q8['latency']['all']['p50_ms']/native['latency']['all']['p50_ms']
        output['comparison']['q8_vs_flash_recommended_query_p95_ratio']=q8['latency']['all']['p95_ms']/native['latency']['all']['p95_ms']
        output['limitations']+=native['limitations']
    (BASE/'comparison.json').write_text(json.dumps(output,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps(output,ensure_ascii=False,indent=2))


if __name__=='__main__':main()
