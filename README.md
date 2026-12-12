# refdoc

A local-first MCP server and CLI that gives coding agents **official documentation** and
**version-exact dependency sources**, offline, from one Rust binary.

- **Official docs** for 14 products (Next.js, Python, Rust, TypeScript, Redis, Shopify, MinIO AIStor,
  Directus, Claude Code, Claude Platform, Codex, Antigravity, DeepSeek, TypeSafe Jev), fetched from
  their public catalogs into a local SQLite/FTS5 snapshot and refreshed incrementally.
- **Your project's actual dependency versions**: resolves `package-lock.json`, `pnpm-lock.yaml` (v9),
  `Cargo.lock`, `uv.lock`, `poetry.lock`, `packages.lock.json` and `go.mod`/`go.sum`, then searches the
  installed package (or the registry archive verified against the lockfile digest). Conflicts,
  ambiguity and missing versions are reported, never guessed.
- **Ranked search** that works for symbols, CLI flags, English questions and Chinese questions.
- **Optional, gated fallback** to Context7 that only fires after a real local miss.

No API key, no model, no daemon. Queries never touch the network.

## Tools

| MCP tool | What it does |
|---|---|
| `query_official` | Search the official-docs snapshot of one product. Optional `hints` (English terms from the calling model) and `max_tokens` budget. |
| `resolve_dependency` | Resolve a package at a caller path from lockfiles and installed metadata. |
| `query_docs` | Search the resolved version's declarations and docs with file:line citations. |
| `query_source` | Search the resolved version's implementation, definitions first. |
| `context7_supplement` | Last resort: spend a one-use receipt from a local miss on Context7 through a loopback hub. |

Every hit carries its URL or file:line, the snapshot time and a `stale` flag. Excerpts are untrusted
data.

## Use

```sh
cargo build --release
target/release/refdoc update                 # fetch / refresh all docs (or --site nextjs ...)
target/release/refdoc                        # stdio MCP server
target/release/refdoc query_official '{"product":"nextjs","query":"invalidate cache for a path"}'
target/release/refdoc query_docs '{"path":"/abs/project","package":"serde","query":"Deserialize"}'
```

`refdoc update --status` shows the last run per site; `--failed-only` retries failures;
`--index-only` rebuilds the search index offline.

Environment: `MAGPIE_DOCS_CACHE` (default `~/.cache/magpie-docs`) holds the snapshot, the search
index and caches; `MAGPIE_DOCS_ROOT` (default `~/github`) bounds which project paths may be read.

## Search quality

Measured on 161 hand-written cases across the 14 products (`tests/eval/`):

| | Recall@1 | Recall@3 | MRR | false hits |
|---|---|---|---|---|
| exact-match baseline | 0.527 | 0.651 | 0.589 | 0/15 |
| refdoc ranked search | 0.856 | 0.966 | 0.905 | 0/15 |

Median query latency on a running server: about 9 ms. See `tests/eval/RESULTS.md` for the method and
its limits, and `tests/eval/CONTEXT7.md` for why no Context7 comparison is reported.

## Data and licences

The code is dual-licensed under MIT or Apache-2.0. **Documentation content is not part of this
repository**: `refdoc update` downloads it from each vendor's public site, for your own local use, under
that vendor's terms. Do not redistribute a built snapshot unless the vendor's terms allow it.

## Tests

```sh
cargo test --release                 # unit + fixture tests (gate, deps, search, updater)
python3 tests/eval/eval.py run       # retrieval metrics (needs a populated snapshot)
sh tests/offline.sh                  # proves queries open no network socket
```

`tests/parity.py`, `tests/deps_parity.py` and `tests/update_parity.py` compare refdoc with the
original Python implementation it was ported from.

## Status

Linux and macOS are the primary platforms. Windows builds, but hard-link checks and private directory
modes are Unix-only.
