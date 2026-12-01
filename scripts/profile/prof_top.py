"""Self/inclusive time per function from a samply profile + presymbolicated sidecar.

usage: python -I prof_top.py <prof.json.gz> [top_n] [filter_substring]
"""
import bisect
import gzip
import json
import sys
from collections import Counter

path = sys.argv[1]
top_n = int(sys.argv[2]) if len(sys.argv) > 2 else 30
needle = sys.argv[3] if len(sys.argv) > 3 else None

prof = json.load(gzip.open(path))
syms = json.load(open(path.replace(".json.gz", ".json.syms.json")))
strings = syms["string_table"]
tables = {}
for lib in syms["data"]:
    rows = sorted(lib["symbol_table"], key=lambda r: r["rva"])
    tables[lib["debug_name"].lower()] = ([r["rva"] for r in rows], rows)

libs = prof["libs"]
thread = max(prof["threads"], key=lambda t: t["samples"]["length"])
st, ft, fn, rt = thread["stackTable"], thread["frameTable"], thread["funcTable"], thread["resourceTable"]
sarr = thread["stringArray"]


def frame_name(fi):
    func = ft["func"][fi]
    res = fn["resource"][func]
    addr = ft["address"][fi]
    if res is None or res < 0 or addr is None or addr < 0:
        return sarr[fn["name"][func]]
    lib = libs[rt["lib"][res]]
    tab = tables.get(lib["debugName"].lower())
    if tab:
        rvas, rows = tab
        i = bisect.bisect_right(rvas, addr) - 1
        if i >= 0 and addr < rows[i]["rva"] + max(rows[i]["size"], 1):
            return strings[rows[i]["symbol"]]
    return f'{lib["name"]}+{addr:#x}'


names = {}
def name_of(fi):
    if fi not in names:
        names[fi] = frame_name(fi)
    return names[fi]

self_t, incl_t = Counter(), Counter()
samples = thread["samples"]
weights = samples.get("weight") or [1] * samples["length"]
total = 0
for s, w in zip(samples["stack"], weights):
    if s is None:
        continue
    w = w or 1
    total += w
    self_t[name_of(st["frame"][s])] += w
    seen = set()
    while s is not None:
        n = name_of(st["frame"][s])
        if n not in seen:
            incl_t[n] += w
            seen.add(n)
        s = st["prefix"][s]


def short(n):
    n = n.replace("implode_core::", "").replace("pipeline::generic::", "g::")
    return n if len(n) <= 95 else n[:92] + "..."

print(f"samples={total}")
print("--- self time ---")
for n, c in self_t.most_common(top_n):
    if needle is None or needle in n:
        print(f"{100*c/total:6.1f}%  {short(n)}")
print("--- inclusive time ---")
for n, c in incl_t.most_common(top_n):
    if needle is None or needle in n:
        print(f"{100*c/total:6.1f}%  {short(n)}")
