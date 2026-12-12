#!/usr/bin/env python3
"""Differential test of resolve_dependency / query_docs / query_source on real projects under ~/github.

Runs the Python magpie-docs and the Rust refdoc against the same lockfiles and installed packages, each
with its own empty cache, and requires identical JSON.
"""
import json, os, re, subprocess, sys, tempfile, tomllib
from pathlib import Path

HOME = Path.home()
PY = HOME / 'github/tools/magpie-docs'
BIN = Path(__file__).resolve().parent.parent / 'target/release/refdoc'
sys.path.insert(0, str(PY))

# Projects under ~/github as `ecosystem:relative/path` arguments, e.g. `cargo:tools/refdoc npm:web/app`.
PROJECTS = [tuple(a.split(':', 1)) for a in sys.argv[1:]]
if not PROJECTS:
    sys.exit('usage: deps_parity.py ECOSYSTEM:PATH ...  (paths relative to ~/github)')
QUERIES = ['Error', 'new', 'default']


def names(eco, proj):
    root = HOME / 'github' / proj
    if eco in ('cargo', 'python'):
        lock = root / ('Cargo.lock' if eco == 'cargo' else 'uv.lock')
        pk = tomllib.loads(lock.read_text()).get('package', [])
        found = [p['name'] for p in pk if p.get('source')]
    else:
        pk = json.loads((root / 'package-lock.json').read_text()).get('packages', {})
        found = [k.split('node_modules/')[-1] for k in pk if k.startswith('node_modules/') and k.count('node_modules/') == 1]
    return sorted(set(found))[:40:3]


def rust(tool, args, cache):
    env = {**os.environ, 'MAGPIE_DOCS_CACHE': cache}
    p = subprocess.run([BIN, tool, json.dumps(args)], capture_output=True, text=True, env=env)
    return json.loads(p.stdout) if p.returncode == 0 else {'error': p.stderr.strip()[:120]}


def python(tool, args, cache):
    env = {**os.environ, 'MAGPIE_DOCS_CACHE': cache}
    p = subprocess.run(['/usr/bin/python3', '-I', str(PY / 'server.py'), tool, json.dumps(args)], capture_output=True, text=True, env=env)
    return json.loads(p.stdout) if p.returncode == 0 else {'error': p.stderr.strip().splitlines()[-1][:120] if p.stderr.strip() else 'failed'}


def comparable(x):
    # Receipts are random tokens: compare only that both sides issued one.
    x = {k: (bool(v) if k == 'receipt' else v) for k, v in x.items()}
    if 'error' in x:  # message text may differ; only the failure matters
        return {'error': True}
    return x


total = same = resolved = searched = 0
diffs = []
with tempfile.TemporaryDirectory() as ca, tempfile.TemporaryDirectory() as cb:
    for eco, proj in PROJECTS:
        path = str(HOME / 'github' / proj)
        for name in names(eco, proj):
            cases = [('resolve_dependency', dict(path=path, package=name, ecosystem=eco))]
            for tool in ('query_docs', 'query_source'):
                for q in QUERIES:
                    cases.append((tool, dict(path=path, package=name, ecosystem=eco, query=q, limit=3)))
            first = python(*cases[0], ca)
            if first.get('status') != 'resolved' or not first.get('directory'):
                cases = cases[:1]
            for tool, args in cases:
                a, b = comparable(python(tool, args, ca)), comparable(rust(tool, args, cb))
                total += 1
                resolved += tool == 'resolve_dependency' and a.get('status') == 'resolved'
                searched += tool != 'resolve_dependency' and a.get('status') == 'matched'
                if a == b:
                    same += 1
                else:
                    diffs.append((tool, eco, proj, name, args.get('query'), a, b))
print(f'calls={total} identical={same} different={len(diffs)} resolved={resolved} matched_searches={searched}')
for tool, eco, proj, name, q, a, b in diffs[:6]:
    print(tool, eco, proj, name, q)
    for k in sorted(set(a) | set(b)):
        if a.get(k) != b.get(k):
            print('   ', k, '| py:', json.dumps(a.get(k))[:200], '| rs:', json.dumps(b.get(k))[:200])
sys.exit(1 if diffs else 0)
