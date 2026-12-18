#!/usr/bin/env python3
"""Differential test of the updater.

1. refdoc fetches all 14 sites into an empty database while recording every response.
2. The Python magpie-docs updater replays exactly those responses into a second empty database.
3. Pages (url, digest, listed, error), catalogs, report counters and indexed sections must match.

    python3 tests/update_parity.py RECORD_DIR   # RECORD_DIR from `REFDOC_RECORD=dir refdoc update`
"""
import json, sqlite3, sys
from pathlib import Path
from urllib.error import HTTPError

sys.path.insert(0, str(Path.home() / 'github/tools/magpie-docs'))
import reference  # noqa: E402

record, rust_db, py_db = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])
replies = {}
for line in (record / 'index.jsonl').read_text().splitlines():
    e = json.loads(line)
    replies[e['url']] = e


def replay(url, etag, modified):
    e = replies.get(url)
    if e is None:
        raise AssertionError('not recorded: ' + url)
    if 'http' in e:
        raise HTTPError(url, e['http'], 'recorded', {}, None)
    if 'error' in e:
        raise ValueError(e['error']) if e.get('value_error') else OSError(e['error'])
    if e.get('not_modified'):
        return None
    body = (record / e['file']).read_bytes()
    return (body if url.endswith('.zip') else body.decode('utf-8-sig')), e['etag'], e['modified']


for site in reference.catalogs:
    reference.sync_site(site, py_db, replay)
reference.rebuild(py_db)


def snapshot(path):
    db = sqlite3.connect(path)
    pages = {r[0]: r[1:] for r in db.execute('SELECT url,site,digest,listed,error FROM pages')}
    sites = {r[0]: (json.loads(r[1]), json.loads(r[2])) for r in db.execute('SELECT site,catalog,report FROM sites')}
    parts = sorted(db.execute('SELECT p.url,parts.title,parts.section,parts.line,parts.body FROM parts JOIN pages p ON p.rowid=parts.page'))
    return pages, sites, parts


rp, rs, rparts = snapshot(rust_db)
pp, ps, pparts = snapshot(py_db)
bad = 0
for url in sorted(set(rp) | set(pp)):
    if rp.get(url) != pp.get(url):
        bad += 1
        if bad <= 8:
            print('PAGE', url, '| rust', rp.get(url), '| python', pp.get(url))
for site in sorted(set(rs) | set(ps)):
    (rc, rr), (pc, pr) = rs[site], ps[site]
    # held and moved exist only in refdoc (0.1.2). Directus also differs from the Python updater
    # since 0.1.2 (new catalog URLs, navigation stubs skipped): compare the other sites.
    strip = lambda r: {k: v for k, v in r.items() if k not in ('finished', 'held', 'moved')}
    if rc != pc or strip(rr) != strip(pr):
        bad += 1
        print('SITE', site, len(rc), len(pc), strip(rr), strip(pr))
if rparts != pparts:
    bad += 1
    diff = [a for a, b in zip(rparts, pparts) if a != b][:3]
    print('PARTS', len(rparts), len(pparts), [d[:4] for d in diff])
print(f'pages rust={len(rp)} python={len(pp)} sections rust={len(rparts)} python={len(pparts)} differences={bad}')
sys.exit(1 if bad else 0)
