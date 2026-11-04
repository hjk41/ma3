"""Synchronous, serial Flash evaluation; credential is accepted only on stdin."""
import collections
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

BASE = Path(__file__).resolve().parent
MODEL = "qwen3.7-text-embedding-flash"
HOST = "dashscope.aliyuncs.com"
PATH = "/compatible-mode/v1/embeddings"


def stats(values):
    result = b.summary(values)
    values = sorted(values)
    x = (len(values) - 1) * .99
    lo, hi = math.floor(x), math.ceil(x)
    result["p99_ms"] = (values[lo] + (values[hi] - values[lo]) * (x - lo)) * 1000
    for threshold in [1, 3, 10]:
        result[f"over_{threshold}s"] = sum(v > threshold for v in values)
    return result


def log(event, **values):
    row = {"time": time.time(), "event": event, **values}
    with (BASE / "aliyun-flash-progress.jsonl").open("a") as f:
        f.write(json.dumps(row, ensure_ascii=False) + "\n")
    print(json.dumps(row, ensure_ascii=False), flush=True)


def main():
    credential = json.load(sys.stdin)["api_key"]
    data = json.loads((BASE / "dataset.json").read_text())
    conn = None
    attempts = []
    calls = []
    total_tokens = 0
    watch = threading.Thread(target=b.monitor, daemon=True)
    watch.start()
    started = time.time()

    def encode(text, phase, identity, round_number=None):
        nonlocal conn, total_tokens
        if b.ABORT.is_set():
            raise RuntimeError("Production health monitor aborted benchmark")
        # Every API call has exactly ONE string. No asynchronous Batch or files API.
        payload = json.dumps({"model": MODEL, "input": text,
                              "dimensions": 1024, "encoding_format": "float"}).encode()
        call_start = time.perf_counter()
        call_wall = time.time()
        last_error = None
        for attempt in range(3):
            tick = time.perf_counter()
            row = {"time": time.time(), "phase": phase, "id": identity,
                   "round": round_number, "attempt": attempt + 1}
            retryable = True
            try:
                if conn is None:
                    conn = http.client.HTTPSConnection(HOST, timeout=30)
                conn.request("POST", PATH, body=payload,
                             headers={"Authorization": "Bearer " + credential,
                                      "Content-Type": "application/json"})
                response = conn.getresponse()
                raw = response.read()
                row["http_status"] = response.status
                obj = json.loads(raw)
                if response.status != 200:
                    code = obj.get("error", {}).get("code", "HTTPError")
                    # Error codes only: never persist provider messages or request headers.
                    row["error"] = str(code)[:100]
                    retryable = response.status in [408, 429, 500, 502, 503, 504]
                    raise RuntimeError("Provider HTTP " + str(response.status))
                entries = obj["data"]
                if len(entries) != 1 or len(entries[0]["embedding"]) != 1024:
                    raise ValueError("Unexpected embedding shape")
                vector = entries[0]["embedding"]
                norm = math.sqrt(sum(x * x for x in vector))
                if not norm > 0 or not all(math.isfinite(x) for x in vector):
                    raise ValueError("Invalid embedding")
                vector = [x / norm for x in vector]
                row.update(seconds=time.perf_counter() - tick, ok=True)
                attempts.append(row)
                usage = obj.get("usage", {})
                tokens = usage.get("total_tokens", usage.get("prompt_tokens", 0))
                total_tokens += tokens
                call = {"time": call_wall, "phase": phase, "id": identity,
                        "round": round_number, "ok": True, "attempts": attempt + 1,
                        "seconds": time.perf_counter() - call_start,
                        "first_attempt_seconds": attempts[-attempt - 1]["seconds"],
                        "tokens": tokens, "response_model": obj.get("model")}
                calls.append(call)
                return vector, call
            except (OSError, http.client.HTTPException, RuntimeError, ValueError, KeyError) as exc:
                row.update(seconds=time.perf_counter() - tick, ok=False)
                row.setdefault("error", type(exc).__name__)
                attempts.append(row)
                last_error = row["error"]
                if conn:
                    conn.close()
                conn = None
                if not retryable or attempt == 2:
                    break
                time.sleep(2 ** attempt)
        calls.append({"time": call_wall, "phase": phase, "id": identity,
                      "round": round_number, "ok": False,
                      "seconds": time.perf_counter() - call_start, "error": last_error})
        raise RuntimeError("Synchronous embedding failed: " + str(last_error))

    try:
        log("start", model=MODEL, dimensions=1024, origin="ma3.io production host",
            protocol="synchronous POST, one string per request, one request at a time",
            plan="80 documents; 3 rounds of 120 queries; 27 length requests")
        for q in data["queries"][:3]:
            encode(f"Instruct: {b.INSTRUCTION}\nQuery: {q['text']}", "warmup", q["id"])
        documents = []
        for i, doc in enumerate(data["documents"]):
            vector, _ = encode(doc["text"], "document", doc["id"])
            documents.append(vector)
            if (i + 1) % 20 == 0:
                log("documents", completed=i + 1)
        vectors = []
        windows = []
        for round_number in range(1, 4):
            window_started = time.time()
            order = list(range(len(data["queries"])))
            random.Random(data["seed"] + round_number - 1).shuffle(order)
            query_vectors = [None] * len(order)
            for pos, i in enumerate(order):
                tick = time.monotonic()
                q = data["queries"][i]
                vector, _ = encode(f"Instruct: {b.INSTRUCTION}\nQuery: {q['text']}",
                                   "query", q["id"], round_number)
                query_vectors[i] = vector
                if (pos + 1) % 20 == 0:
                    log("queries", round=round_number, completed=pos + 1, total=len(order))
                # Cap the benchmark at two requests per second; no concurrent requests.
                time.sleep(max(0, .5 - (time.monotonic() - tick)))
            vectors.append(query_vectors)
            measured = [c for c in calls if c["phase"] == "query" and c["round"] == round_number]
            windows.append({"round": round_number, "started": window_started,
                            "ended": time.time(), "latency": stats([c["seconds"] for c in measured])})
            log("window_complete", **windows[-1])
            b.save("aliyun-flash-checkpoint.json", {"attempts": attempts, "calls": calls,
                                                    "windows": windows, "reported_tokens": total_tokens})
            if round_number < 3:
                time.sleep(15)
        probes = {}
        for size, text in json.loads((BASE / "length-probe-texts.json").read_text()).items():
            encode(text, "length_warmup", size)
            measured = []
            for i in range(8):
                _, call = encode(text, "length", f"{size}:{i}")
                measured.append(call)
            probes[size] = {"actual_tokens_provider": measured[0]["tokens"],
                            **stats([c["seconds"] for c in measured])}
            log("length_probe", length=size, result=probes[size])
        raw_result = {"model": MODEL, "documents": documents, "queries": vectors[0],
                      "query_rounds": vectors, "attempts": attempts, "calls": calls}
        b.save("aliyun-flash-results.json", raw_result)
        metrics, _, details = b.evaluate(raw_result, data)
        repeat_cosines = [sum(x * y for x, y in zip(vectors[0][i], vectors[r][i]))
                          for r in [1, 2] for i in range(len(data["queries"]))]
        query_calls = [c for c in calls if c["phase"] == "query"]
        first_round = [c for c in query_calls if c["round"] == 1]
        doc_calls = [c for c in calls if c["phase"] == "document"]
        errors = collections.Counter(str(a.get("http_status", a.get("error"))) for a in attempts if not a["ok"])
        result = {"model": MODEL, "provider": "Alibaba Cloud DashScope", "dimensions": 1024,
                  "origin": "ma3.io production host", "endpoint": "https://" + HOST + PATH,
                  "synchronous_only": True, "input_texts_per_request": 1, "concurrency": 1,
                  "query_start_interval_min_seconds": .5, "gap_between_rounds_seconds": 15,
                  "query_instruction": b.INSTRUCTION, "query_format": "Instruct: {instruction}\\nQuery: {query}",
                  "started": started, "finished": time.time(), "wall_seconds": time.time() - started,
                  "latency": {"all": stats([c["seconds"] for c in first_round])},
                  "stability_query_latency_360": stats([c["seconds"] for c in query_calls]),
                  "stability_windows": windows,
                  "requests": {"logical": len(calls), "HTTP_attempts": len(attempts),
                               "first_attempt_successes": sum(a["ok"] for a in attempts if a["attempt"] == 1),
                               "first_attempt_failures": sum(not a["ok"] for a in attempts if a["attempt"] == 1),
                               "final_failures": sum(not c["ok"] for c in calls),
                               "retries": sum(a["attempt"] > 1 for a in attempts), "errors": dict(errors)},
                  "reported_tokens": total_tokens, "estimated_list_price_CNY": total_tokens * .125 / 1_000_000,
                  "document_serial": {"documents": len(documents), "seconds": sum(c["seconds"] for c in doc_calls),
                                      "texts_per_second": len(documents) / sum(c["seconds"] for c in doc_calls),
                                      "latency": stats([c["seconds"] for c in doc_calls])},
                  "length_probes": probes, "retrieval": metrics,
                  "repeated_query_vector_cosine": {"n": len(repeat_cosines), "min": min(repeat_cosines),
                                                    "mean": sum(repeat_cosines) / len(repeat_cosines)},
                  "response_models": sorted(set(c["response_model"] for c in calls if c["ok"])),
                  "client_peak_RSS_bytes": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * 1024,
                  "limitations": ["Agent-authored synthetic proxy: 80 technical documents, 120 Chinese/English/mixed queries; not production traffic or MTEB.",
                                  "Three short serial windows at at most two requests per second; not a high-concurrency or long-term SLA test.",
                                  "Latency includes network, provider queue, HTTPS and JSON/vector validation; backend precision/hardware/cache unknown.",
                                  "Quality and comparison latency use first query round; stability uses all three rounds. Repeated requests may benefit from provider caches."]}
        for lang in ["zh", "en", "mixed"]:
            ids = {q["id"] for q in data["queries"] if q["lang"] == lang}
            result["latency"][lang] = stats([c["seconds"] for c in first_round if c["id"] in ids])
        b.save("aliyun-flash-summary.json", result)
        b.save("aliyun-flash-retrieval-details.json", details)
        log("complete", latency=result["latency"]["all"], stability=result["stability_query_latency_360"],
            retrieval=metrics, requests=result["requests"], tokens=total_tokens)
    except Exception as exc:
        b.save("aliyun-flash-failure.json", {"attempts": attempts, "calls": calls,
                                            "error_type": type(exc).__name__})
        log("error", type=type(exc).__name__, message=str(exc).replace(credential, "[REDACTED]")[:300])
        raise SystemExit(1) from None
    finally:
        if conn:
            conn.close()
        b.STOP.set()
        watch.join(timeout=5)
        b.save("aliyun-flash-monitor.json", b.SAMPLES)
        log("finished", production_health=b.production_health())


if __name__ == "__main__":
    main()
