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
