#!/usr/bin/env python3
"""Score refdoc on tests/eval/cases.jsonl.

  validate.py            check that every expected URL exists and contains the `must` text
  run.py [--bin PATH]    print Recall@1/3/5, MRR and the false-hit rate of negative cases
"""
import argparse, json, subprocess, sys, sqlite3
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
DB = Path.home() / '.cache/magpie-docs/official.sqlite'
BIN = HERE.parent.parent / 'target/release/refdoc'

def load(split=None):
    cases = [json.loads(l) for l in (HERE / 'cases.jsonl').read_text().splitlines() if l.strip()]
    for i, c in enumerate(cases):
        c['split'] = 'dev' if i % 2 == 0 else 'test'
    return [c for c in cases if split in (None, c['split'])]

def validate():
    db = sqlite3.connect(DB.as_uri() + '?mode=ro', uri=True)
    bad = 0
    for c in load():
        if c['kind'] == 'negative':
            continue
        rows = db.execute('SELECT url, body FROM pages WHERE site=? AND listed', (c['product'],)).fetchall()
        hits = [(u, b) for u, b in rows if any(e in u for e in c['expect'])]
        ok = bool(hits) and any(c['must'].lower() in b.lower() for _, b in hits)
        if not ok:
            bad += 1
            print('INVALID', c['product'], c['query'], c['expect'], 'pages=%d' % len(hits))
    print('invalid:', bad)
    return bad

def run(binary, limit=5, split=None, auto=False):
    rows = []
    for c in load(split):
        args = dict(query=c['query'], limit=limit) if auto else dict(product=c['product'], query=c['query'], limit=limit)
        p = subprocess.run([binary, 'query_official', json.dumps(args)], capture_output=True, text=True)
        out = json.loads(p.stdout) if p.returncode == 0 else {'status': 'error', 'hits': []}
        urls = [h['url'] for h in out.get('hits', [])]
        rank = next((i + 1 for i, u in enumerate(urls) if any(e in u for e in c['expect'])), None) if c['expect'] else None
        top = out.get('hits', [{}])[0] if out.get('hits') else {}
        c['_examples'] = bool(top.get('examples'))
        rows.append((c, out.get('status'), rank))
    return rows

def report(rows):
    pos = [(c, r) for c, s, r in rows if c['kind'] != 'negative']
    neg = [(c, s) for c, s, r in rows if c['kind'] == 'negative']
    def rec(k, sel):
        sel = list(sel)
        return sum(1 for _, r in sel if r and r <= k) / len(sel) if sel else float('nan')
    def mrr(sel):
        sel = list(sel)
        return sum(1 / r for _, r in sel if r) / len(sel) if sel else float('nan')
    lines = [f'cases={len(rows)} positive={len(pos)} negative={len(neg)}',
             f'Recall@1={rec(1,pos):.3f} Recall@3={rec(3,pos):.3f} Recall@5={rec(5,pos):.3f} MRR={mrr(pos):.3f}',
             f'false_hit_rate={sum(1 for _, s in neg if s == "matched") / len(neg):.3f} ({sum(1 for _, s in neg if s == "matched")}/{len(neg)})']
    by = defaultdict(list)
    for c, r in pos:
        by[c['kind']].append((c, r))
    api = [c for c, r in pos if c['kind'] in ('symbol', 'cli')]
    lines.append(f'examples on top hit: all {sum(c["_examples"] for c, _ in pos)}/{len(pos)}, symbol+cli {sum(c["_examples"] for c in api)}/{len(api)}')
    for kind, sel in sorted(by.items()):
        lines.append(f'  {kind:8} n={len(sel):3} R@1={rec(1,sel):.2f} R@3={rec(3,sel):.2f} MRR={mrr(sel):.2f}')
    return '\n'.join(lines)

if __name__ == '__main__':
    ap = argparse.ArgumentParser()
    ap.add_argument('mode', choices=['validate', 'run'])
    ap.add_argument('--bin', default=str(BIN))
    ap.add_argument('--misses', action='store_true')
    ap.add_argument('--split', choices=['dev', 'test'])
    ap.add_argument('--auto', action='store_true', help='omit the product: cross-product search')
    a = ap.parse_args()
    if a.mode == 'validate':
        sys.exit(1 if validate() else 0)
    rows = run(a.bin, split=a.split, auto=a.auto)
    print(report(rows))
    if a.misses:
        for c, s, r in rows:
            if (c['kind'] != 'negative' and (r is None or r > 3)):
                print('MISS', c['product'], c['kind'], repr(c['query']), 'rank', r)
