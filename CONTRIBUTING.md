# Contributing

- Build and test on Linux or macOS with stable Rust (MSRV 1.88):
  `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --release`.
- Search changes must be measured. Run `target/release/refdoc index` and
  `python3 tests/eval/eval.py run --split dev`, tune only on the dev split, and report the test split
  in `tests/eval/RESULTS.md`. A change that does not move a metric is reverted.
- Every behaviour change needs a test that fails before the change.
- Do not commit databases, downloaded documentation or recordings (`*.sqlite`, `~/.cache/...`).
- New documentation sources: add them to `CATALOGS` with a bounded link filter, a test for the
  filter, and a note on the site's terms in `README.md`.
