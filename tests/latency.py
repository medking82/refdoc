#!/usr/bin/env python3
"""Median / p90 latency of tools/call against a long-running refdoc server."""
import json, subprocess, statistics, sys, time
AUTO = '--auto' in sys.argv  # omit the product: cross-product search
from pathlib import Path
root = Path(__file__).resolve().parent
cases = [json.loads(l) for l in (root / 'eval/cases.jsonl').read_text().splitlines()]
p = subprocess.Popen([str(root.parent / 'target/release/refdoc')], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
def rpc(m):
    p.stdin.write(json.dumps(m) + '\n'); p.stdin.flush()
    return json.loads(p.stdout.readline()) if 'id' in m else None
rpc({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"b","version":"1"}}})
rpc({"jsonrpc":"2.0","method":"notifications/initialized"})
lat = []
for i, c in enumerate(cases * 2):
    t = time.perf_counter()
    rpc({"jsonrpc":"2.0","id":i+1,"method":"tools/call","params":{"name":"query_official","arguments":({} if AUTO else {"product":c['product']}) | {"query":c['query'],"limit":5}}})
    lat.append((time.perf_counter() - t) * 1000)
lat.sort()
print('n=%d median %.1f ms p90 %.1f ms p99 %.1f ms' % (len(lat), statistics.median(lat), lat[int(len(lat)*.9)], lat[int(len(lat)*.99)]))
p.terminate()
