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

## 0.1.3: candidate diversity, page summaries, flags across sections

Snapshot of 2026-12-18 (5,066 pages / 123,600 sections); vendor edits since the P1 run moved the 0.1.2 numbers
without a code change (Recall@3 0.966 to 0.959, six misses). Both rows below use this snapshot.

| | Recall@1 | Recall@3 | Recall@5 | MRR | false hits |
|---|---|---|---|---|---|
| 0.1.2, all | 0.856 | 0.959 | 0.959 | 0.902 | 0/15 |
| 0.1.3, all | 0.877 | 0.979 | 0.993 | 0.927 | 0/15 |
| 0.1.2, dev | 0.863 | 0.945 | 0.945 | 0.897 | 0/8 |
| 0.1.3, dev | 0.890 | 0.986 | 0.986 | 0.929 | 0/8 |
| 0.1.2, test | 0.849 | 0.973 | 0.973 | 0.906 | 0/7 |
| 0.1.3, test | 0.863 | 0.973 | 1.000 | 0.924 | 0/7 |
| 0.1.2, no product | 0.767 | 0.918 | 0.945 | 0.842 | 0/15 |
| 0.1.3, no product | 0.774 | 0.938 | 0.973 | 0.857 | 0/15 |

Changes, each with a unit test that fails without it:

- At most 16 sections of one page among the sidecar candidates. A type page with 608 sections (`primitive.str.html`)
  filled all 120 candidates and hid `std/str/index.html` for the query `str`.
- Page summary: the `"description"` of a leading `json metadata` fence (894 Redis pages) is indexed as its own
  column for every section of the page and scored like a short lead (weight 3). Command titles such as `TTL` or
  `XREADGROUP` share no word with a question; the description does.
- Several flags in one question need to be on the hit's page, with at least one in the hit section, instead of
  all in one section (`python -m ... -X`: no section of `using/cmdline` has both). One flag keeps the strict rule.
  Under this rule an identifier must be a whole token and a flag keeps its case (`-n` is not in `non-negative`).
- `until` is a stop word.

The six misses of 0.1.2: four are now in the top three (XREADGROUP, TTL, Python `-X`, Rust `str`), SCAN moved from
no hit to rank 5, LLEN is still not found ("number of items in a list" shares only `list` with "Returns the length
of a list"; a `number -> count length size` synonym was tried and reverted, it ranked BLMOVEM and LMOVEM first).
One test-split case got worse: "add a member to a sorted set with score" fell from the top three to rank 4.

Limits: these changes were written after reading the six misses, three of them in the test split, so neither
split is a hold-out for them. The per-page cap and the summary weight were chosen on the dev split only (cap 8
and 16, weight 0 to 4); the test split was run before and after, and its Recall@3 did not move (one case gained,
one lost).

Latency (322 calls): median 12.2 ms, p90 24.3 ms, p99 38.9 ms (0.1.2: 9.4 / 17.4 / 37.5); no product: median
34.5 ms. The window query over all matches and the summary lookups cost about 3 ms. Sidecar 240 MB.
