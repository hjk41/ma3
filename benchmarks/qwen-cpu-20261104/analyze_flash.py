"""Offline query-by-query comparisons, including repeat-round ranking stability."""
import json
from collections import Counter
from pathlib import Path

import run_benchmark as b

BASE = Path(__file__).resolve().parent


def load(name):
    return json.loads((BASE / name).read_text())


def main():
    data = load("dataset.json")
    flash = load("aliyun-flash-results.json")
    native = load("aliyun-native-results.json")
    round_metrics, round_rankings = [], []
    for vectors in flash["query_rounds"]:
        metrics, rankings, _ = b.evaluate({"documents": flash["documents"], "queries": vectors}, data)
        round_metrics.append(metrics)
        round_rankings.append(rankings)
    _, native_rankings, native_rows = b.evaluate(native, data)
    missing = Counter()
    missing_details = []
    for q, top5 in zip(data['queries'], native_rankings):
        for relevant in q['relevant_ids']:
            if relevant not in top5:
                missing[(q['lang'], relevant.rsplit(':', 1)[-1])] += 1
                missing_details.append({'query_id': q['id'], 'query': q['text'],
                                        'missing_relevant_id': relevant, 'top5': top5})
    sources = {"fp32": load("retrieval-details.json")["fp32"],
               "q8": load("retrieval-details.json")["q8"],
               "siliconflow_4b": load("siliconflow-retrieval-details.json")["full_2560"],
               "flash_compatible": load("aliyun-flash-retrieval-details.json")}
    paired = {}
    for label, rows in sources.items():
        other = {r["id"]: r for r in rows}
        paired[label] = {}
        for metric in ["hit_at_1", "hit_at_5", "recall_at_5", "mrr", "ndcg_at_10"]:
            differences = [r[metric] - other[r["id"]][metric] for r in native_rows]
            paired[label][metric] = {"flash_recommended_better_queries": sum(d > 1e-10 for d in differences),
                                    "flash_recommended_worse_queries": sum(d < -1e-10 for d in differences),
                                    "tied_queries": sum(abs(d) <= 1e-10 for d in differences),
                                    "mean_difference": sum(differences) / len(differences)}
    output = {"repeat_round_retrieval": round_metrics,
              "repeat_round_top1_agreement_with_first": [sum(a[0] == c[0] for a, c in zip(round_rankings[0], r)) / len(r)
                                                         for r in round_rankings[1:]],
              "repeat_round_top5_overlap_with_first": [sum(len(set(a) & set(c)) / 5 for a, c in zip(round_rankings[0], r)) / len(r)
                                                       for r in round_rankings[1:]],
              "recommended_flash_paired_comparisons": paired,
              "recommended_flash_missing_relevant_documents_by_language": [
                  {'query_language': q, 'document_language': d, 'missing_documents': n}
                  for (q, d), n in sorted(missing.items())],
              "recommended_flash_missing_relevant_details": missing_details,
              "limitations": ["Query-level changes on this small synthetic test are descriptive, not independent statistical evidence for general model superiority.",
                              "Same 120 unique queries are repeated; 360 requests are not 360 independent quality samples."]}
    (BASE / "aliyun-flash-analysis.json").write_text(json.dumps(output, ensure_ascii=False, indent=2) + "\n")
    print(json.dumps(output, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
