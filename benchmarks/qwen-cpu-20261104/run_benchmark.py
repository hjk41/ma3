"""Run isolated llama.cpp FP32/Q8 CPU tests; never modifies live ma3."""
from __future__ import annotations

import hashlib
import http.client
import json
import math
import os
import random
import signal
import statistics
import subprocess
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

BASE = Path(__file__).resolve().parent
PORT = 18081
URL = f"http://127.0.0.1:{PORT}"
STOP = threading.Event()
ABORT = threading.Event()
CURRENT = {"process": None, "mode": None}
SAMPLES = []
PEAKS = {}
INSTRUCTION = "Given a technical troubleshooting question, retrieve passages that explain the relevant cause or solution."


def save(name, value):
    temp = BASE / (name + ".tmp")
    temp.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temp.replace(BASE / name)


def event(kind, **kwargs):
    obj = {"time": time.time(), "event": kind, **kwargs}
    with (BASE / "progress.jsonl").open("a") as f:
        f.write(json.dumps(obj, ensure_ascii=False) + "\n")
    print(json.dumps(obj, ensure_ascii=False), flush=True)


def mem_available():
    return next(int(line.split()[1]) * 1024 for line in Path("/proc/meminfo").read_text().splitlines() if line.startswith("MemAvailable:"))


def production_health():
    active = Path("/opt/ma3_deploy/data/bluegreen/active_port").read_text().strip()
    start = time.perf_counter()
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{active}/healthz", timeout=2) as r:
            r.read()
            return {"ok": r.status == 200, "ms": (time.perf_counter() - start) * 1000}
    except Exception as exc:
        return {"ok": False, "ms": (time.perf_counter() - start) * 1000, "error": type(exc).__name__}


def monitor():
    bad = 0
    last_health = 0.0
    while not STOP.is_set():
        sample = {"time": time.time(), "mode": CURRENT["mode"], "available_bytes": mem_available()}
        proc = CURRENT["process"]
        if proc and proc.poll() is None:
            try:
                status = Path(f"/proc/{proc.pid}/status").read_text()
                for line in status.splitlines():
                    key, _, val = line.partition(":")
                    if key in {"VmRSS", "VmHWM"}:
                        sample[key + "_bytes"] = int(val.split()[0]) * 1024
                rollup = Path(f"/proc/{proc.pid}/smaps_rollup").read_text()
                for line in rollup.splitlines():
                    key, _, val = line.partition(":")
                    if key in {"Pss", "Pss_Anon", "Pss_File"}:
                        sample[key + "_bytes"] = int(val.split()[0]) * 1024
                peak = PEAKS.setdefault(CURRENT["mode"], {})
                for key, val in sample.items():
                    if key.endswith("_bytes") and key != "available_bytes":
                        peak[key] = max(peak.get(key, 0), val)
            except (FileNotFoundError, ProcessLookupError):
                pass
        if time.monotonic() - last_health >= 5:
            sample["production_health"] = production_health()
            last_health = time.monotonic()
            h = sample["production_health"]
            bad = bad + 1 if not h["ok"] or h["ms"] > 1500 else 0
        SAMPLES.append(sample)
        if sample["available_bytes"] < 850 * 1024**2 or bad >= 2:
            event("safety_abort", sample=sample)
            ABORT.set()
            if proc and proc.poll() is None:
                proc.terminate()
            return
        STOP.wait(0.5)


def request(path, body=None, timeout=120):
    if ABORT.is_set():
        raise RuntimeError("Safety monitor aborted benchmark")
    req = urllib.request.Request(URL + path, data=None if body is None else json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.load(r)


def encode(texts):
    start = time.perf_counter()
    obj = request("/v1/embeddings", {"input": texts, "encoding_format": "float", "cache_prompt": False})
    elapsed = time.perf_counter() - start
    rows = sorted(obj["data"], key=lambda x: x["index"])
    vectors = [r["embedding"] for r in rows]
    if len(vectors) != len(texts) or any(len(v) != 1024 for v in vectors):
        raise ValueError("Unexpected embedding shape")
    for vector in vectors:
        norm = math.sqrt(sum(x*x for x in vector))
        if not 0.99 < norm < 1.01 or not all(math.isfinite(x) for x in vector):
            raise ValueError("Invalid or unnormalized embedding")
    return vectors, elapsed, obj.get("usage", {})


def tokens(text):
    return request("/tokenize", {"content": text, "add_special": True})["tokens"]


def summary(values):
    values = sorted(values)
    def percentile(p):
        x = (len(values)-1)*p
        lo, hi = math.floor(x), math.ceil(x)
        return values[lo] + (values[hi]-values[lo])*(x-lo)
    return {"n": len(values), "p50_ms": percentile(.5)*1000, "p95_ms": percentile(.95)*1000,
            "mean_ms": statistics.mean(values)*1000, "min_ms": values[0]*1000, "max_ms": values[-1]*1000}


def binary(name):
    matches = list((BASE / "llama").rglob(name))
    if len(matches) != 1:
        raise RuntimeError(f"Expected one {name}, found {matches}")
    return matches[0]


def prepare_fp32():
    path = BASE / "Qwen3-Embedding-0.6B-f32.gguf"
    if path.exists() and path.stat().st_size > 2_000_000_000:
        return path
    event("convert_fp32_start")
    with (BASE / "convert-fp32.log").open("w") as log:
        subprocess.run([str(binary("llama-quantize")), str(BASE/"Qwen3-Embedding-0.6B-f16.gguf"), str(path), "F32", "1"], stdout=log, stderr=log, check=True)
    event("convert_fp32_done", bytes=path.stat().st_size)
    return path


def run_mode(mode, model, data):
    event("mode_start", mode=mode)
    args = [str(binary("llama-server")), "-m", str(model), "--embedding", "--pooling", "last",
            "--embd-normalize", "2", "--host", "127.0.0.1", "--port", str(PORT),
            "-t", "1", "-tb", "1", "-np", "4", "-c", "4096", "-b", "1024", "-ub", "1024",
            "-ngl", "0", "--threads-http", "2", "--poll", "0", "--no-webui"]
    log = (BASE / f"server-{mode}.log").open("w")
    started = time.perf_counter()
    proc = subprocess.Popen(args, stdout=log, stderr=log)
    CURRENT.update(process=proc, mode=mode)
    try:
        for _ in range(240):
            if proc.poll() is not None:
                raise RuntimeError(f"Server exited {proc.returncode}, see server-{mode}.log")
            try:
                if request("/health", timeout=1).get("status") == "ok":
                    break
            except (OSError, urllib.error.URLError):
                time.sleep(.5)
        else:
            raise TimeoutError("Server loading exceeded 120 seconds")
        startup = time.perf_counter() - started
        for q in data["queries"][:3]:
            encode([f"Instruct: {INSTRUCTION}\nQuery: {q['text']}"])
        documents = data["documents"]
        queries = data["queries"]
        # All dimensions/normalization/instructions and query order match across precisions.
        random_order = list(range(len(queries)))
        random.Random(data["seed"]).shuffle(random_order)
        vectors_d, batch_seconds, batch_tokens = [], [], 0
        for i in range(0, len(documents), 4):
            vecs, elapsed, usage = encode([d["text"] for d in documents[i:i+4]])
            vectors_d.extend(vecs)
            batch_seconds.append(elapsed)
            batch_tokens += usage.get("prompt_tokens", 0)
            if i % 20 == 0:
                event("documents", mode=mode, completed=min(i+4,len(documents)), total=len(documents))
        vectors_q = [None] * len(queries)
        measurements = []
        for pos, i in enumerate(random_order):
            query = queries[i]
            text = f"Instruct: {INSTRUCTION}\nQuery: {query['text']}"
            vecs, elapsed, usage = encode([text])
            vectors_q[i] = vecs[0]
            measurements.append({"id": query["id"], "lang": query["lang"], "seconds": elapsed,
                                 "tokens": usage.get("prompt_tokens", len(tokens(text)))})
            if (pos+1) % 20 == 0:
                event("queries", mode=mode, completed=pos+1, total=len(queries))
        # Equal actual token lengths, not equal characters; uncached fresh model calls.
        probes = {}
        base = f"Instruct: {INSTRUCTION}\nQuery: " + ("排查数据库连接失败、代理超时和模型内存不足。 Check configuration, credentials, memory limits and service connectivity. " * 100)
        long_tokens = request("/tokenize", {"content": base, "add_special": False})["tokens"]
        for length in [128, 256, 512]:
            text = request("/detokenize", {"tokens": long_tokens[:length]})["content"]
            actual = len(tokens(text))
            encode([text])
            times = [encode([text])[1] for _ in range(8)]
            probes[str(length)] = {"actual_tokens": actual, **summary(times)}
            event("probe", mode=mode, length=length, result=probes[str(length)])
        latency = {"all": summary([m["seconds"] for m in measurements])}
        for lang in ["zh", "en", "mixed"]:
            latency[lang] = summary([m["seconds"] for m in measurements if m["lang"] == lang])
        result = {"mode": mode, "backend": "llama.cpp b12080 CPU", "threads": 1, "server_args": args,
                  "startup_seconds": startup, "model_bytes": model.stat().st_size,
                  "latency": latency, "measurements": measurements, "length_probes": probes,
                  "document_batch4": {"documents":len(documents), "seconds":sum(batch_seconds),
                    "texts_per_second":len(documents)/sum(batch_seconds), "prompt_tokens":batch_tokens,
                    "tokens_per_second":batch_tokens/sum(batch_seconds), "request_latency":summary(batch_seconds)},
                  "memory":PEAKS.get(mode,{}), "documents":vectors_d, "queries":vectors_q}
        save(f"results-{mode}.json", result)
        event("mode_done", mode=mode, latency=latency, memory=result["memory"], batch4=result["document_batch4"])
        return result
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        CURRENT.update(process=None, mode=None)
        log.close()


def dot(a, b):
    return sum(x*y for x,y in zip(a,b))


def evaluate(result, data):
    ranked = []
    per_query = []
    for q, vector in zip(data["queries"], result["queries"]):
        order = sorted(range(len(data["documents"])), key=lambda i: dot(vector,result["documents"][i]), reverse=True)
        ids = [data["documents"][i]["id"] for i in order]
        ranks = [ids.index(r)+1 for r in q["relevant_ids"]]
        gains = [int(i in q["relevant_ids"]) for i in ids[:10]]
        dcg = sum(g/math.log2(i+2) for i,g in enumerate(gains))
        idcg = sum(1/math.log2(i+2) for i in range(min(10,len(ranks))))
        per_query.append({"id":q["id"], "lang":q["lang"], "hit_at_1":int(min(ranks)==1),
                          "hit_at_5":int(min(ranks)<=5), "recall_at_5":sum(r<=5 for r in ranks)/len(ranks),
                          "mrr":1/min(ranks), "ndcg_at_10":dcg/idcg, "first_relevant_rank":min(ranks)})
        ranked.append(ids[:5])
    metrics={}
    for lang in ["all","zh","en","mixed"]:
        rows=[r for r in per_query if lang=="all" or r["lang"]==lang]
        metrics[lang]={"n":len(rows), **{k:statistics.mean(r[k] for r in rows) for k in ["hit_at_1","hit_at_5","recall_at_5","mrr","ndcg_at_10"]}}
    return metrics, ranked, per_query


def main():
    if mem_available() < 3800*1024**2:
        raise RuntimeError("Insufficient initial available memory for the isolated test")
    data=json.loads((BASE/"dataset.json").read_text())
    meta={"dataset_sha256":hashlib.sha256((BASE/"dataset.json").read_bytes()).hexdigest(),
          "description":data["description"], "documents":len(data["documents"]), "queries":len(data["queries"]),
          "started_at_unix":time.time(), "production_health_baseline":[production_health() for _ in range(5)],
          "cpu_affinity":sorted(os.sched_getaffinity(0)), "initial_available_bytes":mem_available()}
    save("run-metadata.json",meta)
    watch=threading.Thread(target=monitor,daemon=True)
    watch.start()
    try:
        fp32=prepare_fp32()
        results=[]
        # Smaller model runs first to verify the complete pipeline under low memory.
        for mode,path in [("q8",BASE/"Qwen3-Embedding-0.6B-Q8_0.gguf"),("fp32",fp32)]:
            results.append(run_mode(mode,path,data))
        q8,fp=results
        fmetrics,franks,frows=evaluate(fp,data)
        qmetrics,qranks,qrows=evaluate(q8,data)
        a=fp["documents"]+fp["queries"]
        b=q8["documents"]+q8["queries"]
        cos=[dot(x,y)/(math.sqrt(dot(x,x))*math.sqrt(dot(y,y))) for x,y in zip(a,b)]
        agreement={"mean_cosine":statistics.mean(cos),"min_cosine":min(cos),"p05_cosine":sorted(cos)[int(.05*(len(cos)-1))],
                   "top1_same_fraction":statistics.mean(x[0]==y[0] for x,y in zip(franks,qranks)),
                   "top5_overlap_fraction":statistics.mean(len(set(x)&set(y))/5 for x,y in zip(franks,qranks)),
                   "changed_first_relevant_rank":[{"id":x["id"],"fp32":x["first_relevant_rank"],"q8":y["first_relevant_rank"]} for x,y in zip(frows,qrows) if x["first_relevant_rank"]!=y["first_relevant_rank"]]}
        compact={"metadata":meta,"results":{r["mode"]:{k:v for k,v in r.items() if k not in {"documents","queries","measurements"}} for r in results},
                 "retrieval":{"fp32":fmetrics,"q8":qmetrics},"agreement":agreement,
                 "limitations":["Synthetic 80-document/120-query technical proxy, not production quality or MTEB.",
                  "One CPU core at low priority while production remains online; no two-core saturation test.",
                  "FP32 GGUF obtained by lossless upcast of official F16 GGUF; not a separate original FP32 checkpoint.",
                  "Q8_0 is llama.cpp block weight quantization, not PyTorch dynamic INT8.",
                  "Loopback HTTP end-to-end warm latency, not total ma3 search latency."]}
        save("summary.json",compact)
        save("retrieval-details.json",{"fp32":frows,"q8":qrows,"fp32_top5":franks,"q8_top5":qranks})
        event("complete",agreement=agreement,retrieval=compact["retrieval"])
    finally:
        STOP.set()
        watch.join(timeout=5)
        save("monitor.json",SAMPLES)
        save("memory-peaks.json",PEAKS)
        event("finished",aborted=ABORT.is_set(),production_health=production_health())


if __name__=="__main__":
    try:
        main()
    except Exception as exc:
        event("error",error=type(exc).__name__,message=str(exc))
        raise
