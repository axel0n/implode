"""Histogram of leaf-sample addresses inside one function: python -I hot_addrs.py prof.json.gz <start_hex> <size> [top]"""
import gzip, json, sys
from collections import Counter
prof = json.load(gzip.open(sys.argv[1]))
lo = int(sys.argv[2], 16); hi = lo + int(sys.argv[3]); top = int(sys.argv[4]) if len(sys.argv) > 4 else 40
t = max(prof["threads"], key=lambda t: t["samples"]["length"])
st, ft = t["stackTable"], t["frameTable"]
c = Counter(); tot = 0
for s in t["samples"]["stack"]:
    if s is None: continue
    tot += 1
    a = ft["address"][st["frame"][s]]
    if a is not None and lo <= a < hi: c[a] += 1
inside = sum(c.values())
print(f"total={tot} inside={inside}")
for a, n in sorted(c.most_common(top)):
    print(f"{a:x} {n:5d} {100*n/inside:5.1f}%")
