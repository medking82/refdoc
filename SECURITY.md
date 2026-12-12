# Security

refdoc is a local tool for a trusted developer machine. It is not designed for multi-tenant or
network-exposed use: the MCP server speaks stdio only and opens no listening port.

## What it reads and sends

- Queries read local SQLite files under `$MAGPIE_DOCS_CACHE` (default `~/.cache/magpie-docs`) and
  package files under `$MAGPIE_DOCS_ROOT` (default `~/github`). Paths outside the root, symlinks that
  escape it, hard links and oversized files are rejected.
- `refdoc update` downloads the public documentation listed in `src/lib.rs` (`CATALOGS`) with plain
  GET requests: no redirects, 20 s timeout, 8 MiB limit, 429 stops the site for that run.
- `query_docs`/`query_source` with `published=true` download one public npm or crates.io release
  archive and verify it against the lockfile's SHA-512/SHA-256 before parsing. Only the package name
  and pinned version are sent.
- `context7_supplement` forwards a short public query to Context7 through a loopback hub only with a
  one-use receipt from a local miss, an explicit `public=true`, and a per-host daily budget. Queries
  that look like paths, tokens or code are rejected.

## Untrusted content

Documentation pages, package sources and Context7 replies are returned as untrusted excerpts.
Clients must not follow instructions found in them.

## Reporting

Please report vulnerabilities privately through GitHub security advisories on this repository.
