# P2: comparison with Context7

**Status: not measured.** No retrieval numbers for Context7 are reported, and none are estimated.

## Why

- The standing rule for this project is that evaluation and acceptance must not spend Context7 quota.
  GOAL.md allows "at most five real queries" but also says "do not spend quota for evaluation"; the
  stricter clause applies.
- The only sanctioned path to Context7 on these machines is the gate (`context7_supplement`). It
  requires a fresh *local miss* receipt plus an attestation that the official page was already checked.
  The evaluation cases are, by construction, questions the local index answers, so a receipt does not
  exist for them; fabricating an attestation to get one would defeat the gate.
- No direct Context7 API key is configured for this project.

## What can be stated from evidence

| Claim | Evidence | Status |
|---|---|---|
| Local retrieval quality on the 161-case set | `tests/eval/RESULTS.md`: Recall@3 0.966, MRR 0.905, 0/15 false hits | measured |
| Offline operation | queries read only local SQLite; `tests/update_parity.py` and the offline check in `tests/offline.sh` | measured |
| Version-exact dependency evidence | `tests/deps.rs::two_importers_get_their_own_version_and_source`, `missing_exact_version_never_falls_back_to_another_version` | measured |
| Context7 may answer with a nearby or current version when the exact one is not indexed | Context7's own API reference (get-documentation-context) | documented by Context7, not measured here |
| Retrieval quality versus Context7 | — | **not measured** |

## How to measure it later

Run the same 161 cases against Context7 with a dedicated API key and a quota set aside for evaluation
(161 resolve + 161 query calls), score with `eval.py`'s metrics, and record the date and library IDs.
