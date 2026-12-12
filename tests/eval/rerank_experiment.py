#!/usr/bin/env python3
"""P6.3 experiment: does a cross-encoder reranker improve refdoc's ranking?

Reranks refdoc's top-10 (title / section / snippet) with BAAI/bge-reranker-v2-m3 on the GPU and
compares Recall@1/3 and MRR with refdoc's own order, per split. A fused score (reranker + lambda /
(1 + original rank)) is tuned on dev only and reported on test.

    ~/.local/share/refdoc-rerank/.venv/bin/python tests/eval/rerank_experiment.py
"""
import json, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
BIN = HERE.parent.parent / 'target/release/refdoc'
sys.path.insert(0, str(HERE))
from eval import load  # noqa: E402

from sentence_transformers import CrossEncoder  # noqa: E402

model = CrossEncoder('BAAI/bge-reranker-v2-m3', device='cuda', max_length=512)
cases = [c for c in load() if c['kind'] != 'negative']
rows = []
t_rerank = []
for c in cases:
    out = json.loads(subprocess.run([BIN, 'query_official', json.dumps(dict(product=c['product'], query=c['query'], limit=10))],
                                    capture_output=True, text=True).stdout)
    hits = out.get('hits', [])
    if not hits:
        rows.append((c, [], []))
        continue
    passages = [f"{h['title']} / {h['section']}\n{h['snippet'][:1000]}" for h in hits]
    t = time.perf_counter()
    scores = [float(s) for s in model.predict([(c['query'], p) for p in passages], batch_size=16)]
    t_rerank.append((time.perf_counter() - t) * 1000)
    rows.append((c, [h['url'] for h in hits], scores))


def rank_of(c, urls):
    return next((i + 1 for i, u in enumerate(urls) if any(e in u for e in c['expect'])), None)


def metrics(sel, order):
    ranks = [rank_of(c, order(urls, scores)) for c, urls, scores in sel]
    n = len(ranks)
    return dict(R1=sum(1 for r in ranks if r == 1) / n, R3=sum(1 for r in ranks if r and r <= 3) / n,
                MRR=sum(1 / r for r in ranks if r) / n)


def original(urls, scores):
    return urls


def fused(lam):
    def order(urls, scores):
        keyed = [(s + lam / (1 + i), u) for i, (u, s) in enumerate(zip(urls, scores))]
        return [u for _, u in sorted(keyed, key=lambda x: -x[0])]
    return order


dev = [r for r in rows if r[0]['split'] == 'dev']
test = [r for r in rows if r[0]['split'] == 'test']
grid = [0.0, 0.5, 1, 2, 4, 8]
best = max(grid, key=lambda lam: (metrics(dev, fused(lam))['MRR'], -lam))
report = {
    'cases': len(rows),
    'rerank_ms_median_per_query': sorted(t_rerank)[len(t_rerank) // 2],
    'dev': {'refdoc': metrics(dev, original), 'rerank_only': metrics(dev, fused(0.0)), f'fused_lambda_{best}': metrics(dev, fused(best))},
    'test': {'refdoc': metrics(test, original), 'rerank_only': metrics(test, fused(0.0)), f'fused_lambda_{best}': metrics(test, fused(best))},
}
print(json.dumps(report, indent=1))
(HERE / 'rerank_experiment.json').write_text(json.dumps(report, indent=1) + '\n')
