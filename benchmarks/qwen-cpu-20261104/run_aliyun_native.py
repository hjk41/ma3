"""Check recommended query/document parameters through synchronous DashScope."""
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
from run_aliyun_flash import stats

BASE = Path(__file__).resolve().parent
MODEL = "qwen3.7-text-embedding-flash"
HOST = "dashscope.aliyuncs.com"
PATH = "/api/v1/services/embeddings/text-embedding/text-embedding"


def log(event, **values):
    obj = {"time": time.time(), "event": event, **values}
    with (BASE / "aliyun-native-progress.jsonl").open("a") as f:
        f.write(json.dumps(obj, ensure_ascii=False) + "\n")
    print(json.dumps(obj, ensure_ascii=False), flush=True)


def main():
    key = json.load(sys.stdin)["api_key"]
    data = json.loads((BASE / "dataset.json").read_text())
    conn = None
    attempts = []
    calls = []
    total_tokens = 0
    started = time.time()
    watch = threading.Thread(target=b.monitor, daemon=True)
    watch.start()

    def encode(text, kind, identity):
        nonlocal conn, total_tokens
        if b.ABORT.is_set():
            raise RuntimeError("Production health monitor aborted benchmark")
        parameters = {"text_type": kind, "dimension": 1024, "output_type": "dense"}
        if kind == "query":
            parameters["instruct"] = b.INSTRUCTION
        payload = json.dumps({"model": MODEL, "input": {"texts": [text]},
                              "parameters": parameters}).encode()
        all_start = time.perf_counter()
        for attempt in range(3):
            tick = time.perf_counter()
            row = {"time": time.time(), "kind": kind, "id": identity, "attempt": attempt + 1}
            retryable = True
            try:
                if conn is None:
                    conn = http.client.HTTPSConnection(HOST, timeout=30)
                conn.request("POST", PATH, body=payload,
                             headers={"Authorization": "Bearer " + key, "Content-Type": "application/json"})
                response = conn.getresponse()
                obj = json.loads(response.read())
                row["http_status"] = response.status
                if response.status != 200:
                    row["error"] = str(obj.get("code", "HTTPError"))[:100]
                    retryable = response.status in [408, 429, 500, 502, 503, 504]
                    raise RuntimeError("Provider HTTP " + str(response.status))
                entries = obj["output"]["embeddings"]
                if len(entries) != 1 or len(entries[0]["embedding"]) != 1024:
                    raise ValueError("Unexpected embedding shape")
                vector = entries[0]["embedding"]
                norm = math.sqrt(sum(x * x for x in vector))
                if not norm > 0 or not all(math.isfinite(x) for x in vector):
                    raise ValueError("Invalid vector")
                vector = [x / norm for x in vector]
                row.update(ok=True, seconds=time.perf_counter() - tick)
                attempts.append(row)
                tokens = obj.get("usage", {}).get("total_tokens", 0)
                total_tokens += tokens
                call = {"time": row["time"], "id": identity, "kind": kind,
                        "seconds": time.perf_counter() - all_start, "attempts": attempt + 1, "tokens": tokens}
                calls.append(call)
                return vector
            except (OSError, http.client.HTTPException, RuntimeError, ValueError, KeyError) as exc:
                row.update(ok=False, seconds=time.perf_counter() - tick)
                row.setdefault("error", type(exc).__name__)
                attempts.append(row)
                if conn:
                    conn.close()
                conn = None
                if not retryable or attempt == 2:
                    raise RuntimeError("Synchronous DashScope failure: " + row["error"]) from None
                time.sleep(2 ** attempt)

    try:
        log("start", model=MODEL, protocol="synchronous, serial, one text per request",
            query_parameters={"text_type": "query", "instruct": b.INSTRUCTION, "dimension": 1024})
        documents = []
        for i, doc in enumerate(data["documents"]):
            documents.append(encode(doc["text"], "document", doc["id"]))
            if (i + 1) % 20 == 0:
                log("documents", completed=i + 1)
        order = list(range(len(data["queries"])))
        random.Random(data["seed"]).shuffle(order)
        query_vectors = [None] * len(order)
        for pos, i in enumerate(order):
            q = data["queries"][i]
            query_vectors[i] = encode(q["text"], "query", q["id"])
            if (pos + 1) % 20 == 0:
                log("queries", completed=pos + 1)
        result = {"documents": documents, "queries": query_vectors, "attempts": attempts, "calls": calls}
        b.save("aliyun-native-results.json", result)
        metrics, ranked, details = b.evaluate(result, data)
        query_calls = [c for c in calls if c["kind"] == "query"]
        summary = {"model": MODEL, "provider": "Alibaba Cloud DashScope", "dimensions": 1024,
                   "endpoint": "https://" + HOST + PATH,
                   "synchronous_only": True, "input_texts_per_request": 1, "concurrency": 1,
                   "origin": "ma3.io production host", "started": started, "finished": time.time(),
                   "wall_seconds": time.time() - started,
                   "query_parameters": {"text_type": "query", "instruct": b.INSTRUCTION, "dimension": 1024},
                   "document_parameters": {"text_type": "document", "dimension": 1024},
                   "latency": {"all": stats([c["seconds"] for c in query_calls])},
                   "retrieval": metrics, "reported_tokens": total_tokens,
                   "estimated_list_price_CNY": total_tokens * .125 / 1_000_000,
                   "requests": {"logical": len(calls), "HTTP_attempts": len(attempts),
                                "first_attempt_failures": sum(not a["ok"] for a in attempts if a["attempt"] == 1),
                                "retries": sum(a["attempt"] > 1 for a in attempts), "final_failures": 0},
                   "client_peak_RSS_bytes": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * 1024,
                   "limitations": ["Same synthetic 80-document/120-query proxy; not production traffic or MTEB.",
                                   "Additional single serial window with provider-recommended query parameters; not a long-term/high-concurrency SLA."]}
        for lang in ["zh", "en", "mixed"]:
            ids = {q["id"] for q in data["queries"] if q["lang"] == lang}
            summary["latency"][lang] = stats([c["seconds"] for c in query_calls if c["id"] in ids])
        b.save("aliyun-native-summary.json", summary)
        b.save("aliyun-native-retrieval-details.json", {"details": details, "top5": ranked})
        log("complete", latency=summary["latency"]["all"], retrieval=metrics,
            requests=summary["requests"], tokens=total_tokens)
    except Exception as exc:
        b.save("aliyun-native-failure.json", {"attempts": attempts, "calls": calls, "error_type": type(exc).__name__})
        log("error", type=type(exc).__name__, message=str(exc).replace(key, "[REDACTED]")[:300])
        raise SystemExit(1) from None
    finally:
        if conn:
            conn.close()
        b.STOP.set()
        watch.join(timeout=5)
        b.save("aliyun-native-monitor.json", b.SAMPLES)
        log("finished", production_health=b.production_health())


if __name__ == "__main__":
    main()
