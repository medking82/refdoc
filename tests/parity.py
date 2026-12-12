#!/usr/bin/env python3
"""Compare refdoc (Rust) with magpie-docs (Python) on the same live database."""
import json, os, random, sqlite3, subprocess, sys
from pathlib import Path
sys.path.insert(0, str(Path.home() / 'github/tools/magpie-docs'))
import reference as ref

BIN = Path(__file__).resolve().parent.parent / 'target/release/refdoc'
random.seed(7)
db = sqlite3.connect(ref.DB.as_uri() + '?mode=ro', uri=True)
cases = []
for product in ref.catalogs:
    titles = [r[0] for r in db.execute(
        "SELECT DISTINCT title FROM parts JOIN pages p ON p.rowid=parts.page WHERE p.site=? AND length(title) BETWEEN 3 AND 60", (product,))]
    for t in random.sample(titles, min(24, len(titles))):
        cases.append(dict(product=product, query=t, limit=3))
    bodies = [r[0] for r in db.execute(
        "SELECT parts.body FROM parts JOIN pages p ON p.rowid=parts.page WHERE p.site=? LIMIT 400", (product,))]
    for b in random.sample(bodies, min(8, len(bodies))):
        words = [w for w in b.split() if w.isalpha() and len(w) > 5][:3]
        if words:
            cases.append(dict(product=product, query=' '.join(words), limit=2))
    cases += [dict(product=product, query='如何核对这个接口', hints=['--help', 'config.toml', 'foo_bar'], limit=2),
              dict(product=product, query='zzzqqq nonexistent', limit=1),
              dict(product=product, query='--version', limit=2),
              dict(product=product, query='a.b.c/d_e', limit=1)]

def rust(case):
    p = subprocess.run([BIN, 'query_official', json.dumps(case)], capture_output=True, text=True,
                       env={**os.environ, 'REFDOC_LEGACY': '1'})
    return json.loads(p.stdout) if p.returncode == 0 else {'error': p.stderr.strip()[:200]}

def python(case):
    return ref.search(case)

diffs = []
for case in cases:
    a, b = python(case), rust(case)
    if a != b:
        diffs.append((case, a, b))
print(f'cases={len(cases)} identical={len(cases) - len(diffs)} different={len(diffs)}')
for case, a, b in diffs[:5]:
    print(json.dumps(case, ensure_ascii=False))
    for ha, hb in zip(a.get('hits', []), b.get('hits', [])):
        for k in ha:
            if ha[k] != hb.get(k):
                print('  ', k, repr(ha[k])[:160], '|', repr(hb.get(k))[:160])
    print('  py', a.get('status'), len(a.get('hits', [])), '| rs', b.get('status'), len(b.get('hits', [])), b.get('error', ''))
sys.exit(1 if diffs else 0)
