# P1 results: ranked search vs. the exact-match baseline

Command: `cargo build --release && target/release/refdoc index && python3 tests/eval/eval.py run [--split dev|test]`
Corpus: 161 cases (146 positive, 15 negative) over the 14 products, snapshot of 5,001 pages / 121,692 sections.

Baseline = commit f6019a2 (Python-identical exact AND search). Ranked = sidecar FTS5 index (Porter stems, camelCase parts, URL words),
OR retrieval over the rarest query words, feature re-ranking, Chinese glossary, unknown-word and verbatim-identifier guards.

| | Recall@1 | Recall@3 | Recall@5 | MRR | false hits |
|---|---|---|---|---|---|
| baseline, all | 0.527 | 0.651 | 0.671 | 0.589 | 0/15 |
| ranked, all | 0.856 | 0.966 | 0.966 | 0.905 | 0/15 |
| baseline, test split | 0.562 | 0.671 | 0.699 | 0.617 | 0/7 |
| ranked, test split | 0.849 | 0.973 | 0.973 | 0.906 | 0/7 |

Latency (long-running server, 322 calls, `tests/latency.py`): median 9.4 ms, p90 17.4 ms, p99 37.5 ms.
Sidecar index: built in about 4 s, 232 MB.

## Limits of this evidence

- The dev/test split was fixed after the first design pass: features and the Chinese glossary were written after I saw the full baseline misses,
  so the test split is not a clean hold-out. Only the last tuning rounds (PRELIM, candidate limits) used the dev split alone.
- One negative case was replaced after review: "teleportation hooks" is a real Claude Code feature, so it was not a valid negative.
- Cases were written by hand against page URLs (checked by `eval.py validate`), not graded by a model, but a single author wrote all of them.
- Remaining misses are semantic gaps without lexical overlap ("how long until a key expires" -> TTL, "number of items in a list" -> LLEN).

## P6.1 Cross-product search (no product given)

Command: `python3 tests/eval/eval.py run --auto [--split dev|test]`; the server searches all 14 products in parallel,
keeps the best four and merges hits by one score (`tests/latency.py --auto` for latency).

| | Recall@1 | Recall@3 | Recall@5 | MRR | false hits |
|---|---|---|---|---|---|
| product given (reference) | 0.856 | 0.966 | 0.966 | 0.905 | 0/15 |
| no product, all | 0.767 | 0.925 | 0.952 | 0.845 | 0/15 |
| no product, dev | 0.753 | 0.904 | 0.932 | 0.825 | 0/8 |
| no product, test | 0.781 | 0.945 | 0.973 | 0.865 | 0/7 |

Gate: Recall@3 >= 0.90 with no false hits: met. Latency: median 22.5 ms, p90 32.9 ms (product given: 8.1 ms).
Cross-product misses issue no Context7 receipt; the caller retries with one `product`.

## P6.2 Code examples

Ranked hits carry `examples` (language, code; at most three blocks of 1200 characters): fenced blocks of the
matched section; if it has none, blocks from the page's other sections that mention a query word; Python's text
docs use indented literal blocks (doctests get `pycon`). Retrieval metrics are unchanged.

| examples on the top hit | all positive cases | symbol + cli cases |
|---|---|---|
| matched section only | 42/146 | 20/55 |
| + same-page sections mentioning a query word | 108/146 | 37/55 |
| + Python literal blocks | 121/146 | 42/55 |

Latency with examples: median 8.7 ms (one product), 26.8 ms (cross-product). The Python literal-block test was
written after the implementation, not before.

## P6.3 Cross-encoder reranking: rejected

`tests/eval/rerank_experiment.py` reranked refdoc's top 10 (title / section / snippet) with BAAI/bge-reranker-v2-m3
on an RTX 5080 (median 89 ms per query) and tuned a fused score (reranker + lambda / (1 + original rank)) on dev only.
Results in `tests/eval/rerank_experiment.json`:

| split | order | Recall@1 | Recall@3 | MRR |
|---|---|---|---|---|
| dev | refdoc | 0.863 | 0.959 | 0.904 |
| dev | reranker only | 0.685 | 0.877 | 0.792 |
| dev | fused, lambda 1 | 0.863 | 0.945 | 0.905 |
| test | refdoc | 0.849 | 0.973 | 0.909 |
| test | reranker only | 0.589 | 0.822 | 0.718 |
| test | fused, lambda 1 | 0.822 | 0.945 | 0.886 |

The gate required Recall@1 and MRR to improve on both splits; neither the reranker alone nor the fused score does,
so no reranking was added to refdoc. Likely reasons: the snippets are 1,000-character excerpts that often omit the
title context the cross-encoder needs, and many cases are exact API symbols where lexical title matching is already
precise. The refdoc binary was rebuilt once during the run (a URI fix only; ranking unchanged).
