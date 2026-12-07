#!/usr/bin/env python3
"""Render the README hero and charts (light + dark PNGs) from docs/assets/bench.json.

Each image is an HTML page with an inline SVG, screenshotted by a headless Chromium
(Edge/Chrome) with a transparent background. The Satoshi font (Fontshare, free licence)
is downloaded at run time and is not stored in the repo.

    python scripts/readme_art.py
"""
import json
import math
import os
import re
import shutil
import subprocess
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "docs" / "assets"
DATA = json.loads((OUT / "bench.json").read_text())
TOOLS = DATA["tools"]
ORIG_MB = DATA["original_bytes"] / 1e6

THEMES = {
    "light": dict(ink="#0b0d10", soft="#6b7178", faint="#c9ced3", line="#e6e9ec", accent="#0fa58c"),
    "dark": dict(ink="#eef3f2", soft="#8b9592", faint="#3a4146", line="#22282d", accent="#4ce0c5"),
}

RIVALS = ["xz -9e", "Brotli 11", "zstd -22", "zstd -19"]
MODES = ["fast", "balanced", "neutron", "hadron"]

def total(tool, key="bytes"):
    return sum(v[key] for v in TOOLS[tool].values())

def fonts(tmp: Path) -> str:
    css = urllib.request.urlopen(
        "https://api.fontshare.com/v2/css?f[]=satoshi@500,700,900&display=swap"
    ).read().decode()
    faces = []
    for block in css.split("@font-face")[1:]:
        url = re.search(r"url\('(//[^']+\.woff2)'\)", block).group(1)
        weight = re.search(r"font-weight:\s*(\d+)", block).group(1)
        f = tmp / f"satoshi-{weight}.woff2"
        if not f.exists():
            f.write_bytes(urllib.request.urlopen("https:" + url).read())
        faces.append(
            f"@font-face{{font-family:Satoshi;src:url('{f.as_uri()}') format('woff2');font-weight:{weight}}}"
        )
    return "".join(faces)

def page(svg: str, w: int, h: int, face: str) -> str:
    return (
        f"<!doctype html><html><head><meta charset='utf-8'><style>{face}"
        "html,body{margin:0;background:transparent}"
        "svg{display:block;font-family:Satoshi,sans-serif}</style></head>"
        f"<body>{svg}</body></html>"
    )

def hero(t, w=1600, h=520):
    pulls = [0, -0.132, -0.1334, -0.1114, -0.1125, -0.0844, -0.1114]
    size = 230
    spans = "".join(
        f"<tspan dx='{p * size:.1f}'>{c}</tspan>" for c, p in zip("implode", pulls)
    )
    pct = (1 - total("neutron") / total("zstd -22")) * 100
    return f"""<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>
  <text x='{w/2}' y='300' text-anchor='middle' font-weight='900' font-size='{size}'
        fill='{t["ink"]}' letter-spacing='-4'>{spans}</text>
  <text x='{w/2}' y='400' text-anchor='middle' font-weight='500' font-size='34'
        fill='{t["soft"]}'>lossless compression, {pct:.0f}% smaller than zstd -22</text>
</svg>"""

def leftover(t, w=1600):
    rows = [("implode", "neutron")] + [(r, r) for r in ["xz -9e", "Brotli 11", "zstd -22"]]
    dot = 10
    label_w = 260
    most = math.ceil(max(total(k) for _, k in rows) / 1e6)
    step = (w - label_w - 240) / most  # leaves room for the "x MB" label
    row_h = 2 * dot + 52
    top = 150
    h = top + row_h * len(rows) + 60
    out = [
        f"<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>",
        f"<text x='60' y='70' font-weight='700' font-size='40' fill='{t['ink']}'>what's left of {ORIG_MB:.0f} MB</text>",
        f"<text x='60' y='110' font-weight='500' font-size='24' fill='{t['soft']}'>one dot per megabyte, 22 real files</text>",
    ]
    for i, (label, key) in enumerate(rows):
        mb = total(key) / 1e6
        y0 = top + i * row_h
        hot = key == "neutron"
        col = t["accent"] if hot else t["faint"]
        out.append(
            f"<text x='60' y='{y0 + 26}' font-weight='{900 if hot else 700}' font-size='30' "
            f"fill='{t['ink'] if hot else t['soft']}'>{label}</text>"
        )
        whole = int(mb)
        frac = mb - whole
        for k in range(whole + (1 if frac > 0.05 else 0)):
            cx = label_w + k * step
            cy = y0 + 16
            r = dot if k < whole else dot * math.sqrt(frac)
            out.append(f"<circle cx='{cx:.1f}' cy='{cy:.1f}' r='{r:.1f}' fill='{col}'/>")
        out.append(
            f"<text x='{w - 60}' y='{y0 + 26}' text-anchor='end' font-weight='700' font-size='30' "
            f"fill='{t['ink'] if hot else t['soft']}'>{mb:.1f} MB</text>"
        )
    out.append("</svg>")
    return "\n".join(out), h

def scatter(t, w=1600, h=900):
    L, R, T, B = 150, 80, 150, 130
    pts = {k: (total(k, "secs"), total(k) / 1e6) for k in MODES + RIVALS}
    x0, x1 = math.log10(5), math.log10(1000)
    y0, y1 = 22, 37
    X = lambda s: L + (math.log10(s) - x0) / (x1 - x0) * (w - L - R)
    Y = lambda mb: T + (y1 - mb) / (y1 - y0) * (h - T - B)
    out = [
        f"<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>",
        f"<text x='60' y='70' font-weight='700' font-size='40' fill='{t['ink']}'>size vs. time</text>",
        f"<text x='60' y='110' font-weight='500' font-size='24' fill='{t['soft']}'>whole corpus, encode wall time (log). down and left is better.</text>",
    ]
    for s in [10, 30, 100, 300, 1000]:
        x = X(s)
        out.append(f"<line x1='{x:.0f}' y1='{T}' x2='{x:.0f}' y2='{h - B}' stroke='{t['line']}' stroke-width='2'/>")
        out.append(f"<text x='{x:.0f}' y='{h - B + 44}' text-anchor='middle' font-weight='500' font-size='22' fill='{t['soft']}'>{s} s</text>")
    for mb in [24, 28, 32, 36]:
        y = Y(mb)
        out.append(f"<line x1='{L}' y1='{y:.0f}' x2='{w - R}' y2='{y:.0f}' stroke='{t['line']}' stroke-width='2'/>")
        out.append(f"<text x='{L - 20}' y='{y + 8:.0f}' text-anchor='end' font-weight='500' font-size='22' fill='{t['soft']}'>{mb} MB</text>")
    path = " ".join(f"{'M' if i == 0 else 'L'}{X(pts[m][0]):.1f},{Y(pts[m][1]):.1f}" for i, m in enumerate(MODES))
    out.append(f"<path d='{path}' fill='none' stroke='{t['accent']}' stroke-width='5' stroke-linecap='round' stroke-linejoin='round'/>")
    for m in MODES:
        x, y = X(pts[m][0]), Y(pts[m][1])
        big = m == "neutron"
        out.append(f"<circle cx='{x:.1f}' cy='{y:.1f}' r='{16 if big else 11}' fill='{t['accent']}'/>")
        dy = 52 if m != "fast" else -30
        out.append(f"<text x='{x:.1f}' y='{y + dy:.1f}' text-anchor='middle' font-weight='{900 if big else 700}' font-size='{30 if big else 24}' fill='{t['ink']}'>{m}</text>")
    for k in RIVALS:
        x, y = X(pts[k][0]), Y(pts[k][1])
        out.append(f"<circle cx='{x:.1f}' cy='{y:.1f}' r='11' fill='none' stroke='{t['soft']}' stroke-width='4'/>")
        anchor, dx, dy = ("start", 22, 9)
        if k == "zstd -19":
            anchor, dx, dy = ("end", -22, -14)
        if k == "zstd -22":
            dy = -14
        out.append(f"<text x='{x + dx:.1f}' y='{y + dy:.1f}' text-anchor='{anchor}' font-weight='700' font-size='24' fill='{t['soft']}'>{k}</text>")
    out.append("</svg>")
    return "\n".join(out)

KINDS = [
    ("server logs", ["android.log", "apache.log", "hdfs.log", "linux.log", "mac.log",
                     "openssh.log", "proxifier.log", "zookeeper.log"]),
    ("spreadsheets", ["appliances-energy.csv", "iem-nyc-2023.csv", "owid-co2.csv",
                      "owid-energy.csv", "ghcn-centralpark.dly"]),
    ("programs", ["edgehtml.dll", "git.elf", "notepad.exe", "windows-ui-xaml.dll"]),
    ("database dumps", ["chinook.sql"]),
    ("JSON", ["github-2012-01-01-0.json"]),
    ("text & code", ["dictsrctext.bin", "enwik8-10m.bin", "sourcetree.tar"]),
]

def kinds(t, w=1600):
    neu, z = TOOLS["neutron"], TOOLS["zstd -22"]
    cols, tile_w, tile_h, gap = 3, 480, 230, 20
    top = 150
    h = top + 2 * tile_h + gap + 40
    out = [
        f"<svg xmlns='http://www.w3.org/2000/svg' width='{w}' height='{h}'>",
        f"<text x='60' y='70' font-weight='700' font-size='40' fill='{t['ink']}'>smaller than zstd -22, by kind of data</text>",
        f"<text x='60' y='110' font-weight='500' font-size='24' fill='{t['soft']}'>implode default mode, same files, same machine</text>",
    ]
    for i, (name, files) in enumerate(KINDS):
        a = sum(neu[f]["bytes"] for f in files)
        b = sum(z[f]["bytes"] for f in files)
        pct = (1 - a / b) * 100
        x = 60 + (i % cols) * (tile_w + gap)
        y = top + (i // cols) * (tile_h + gap)
        out.append(f"<rect x='{x}' y='{y}' width='{tile_w}' height='{tile_h}' rx='22' fill='none' stroke='{t['line']}' stroke-width='3'/>")
        out.append(f"<text x='{x + 40}' y='{y + 130}' font-weight='900' font-size='110' letter-spacing='-5' fill='{t['accent'] if pct >= 10 else t['ink']}'>{pct:.0f}%</text>")
        out.append(f"<text x='{x + 44}' y='{y + 185}' font-weight='700' font-size='30' fill='{t['soft']}'>{name}</text>")
    out.append("</svg>")
    return "\n".join(out), h

def browser():
    for c in [os.environ.get("CHROME", ""),
              r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
              r"C:\Program Files\Google\Chrome\Application\chrome.exe"]:
        if c and Path(c).is_file():
            return c
    for n in ("google-chrome", "chromium", "microsoft-edge"):
        if shutil.which(n):
            return shutil.which(n)
    raise SystemExit("need a Chromium browser (set CHROME=...)")

def shoot(html: str, w: int, h: int, png: Path, tmp: Path):
    src = tmp / (png.stem + ".html")
    src.write_text(html, encoding="utf-8")
    subprocess.run([browser(), "--headless", "--disable-gpu", "--hide-scrollbars",
                    "--force-device-scale-factor=1", "--default-background-color=00000000",
                    "--allow-file-access-from-files", "--virtual-time-budget=3000",
                    f"--window-size={w},{h}", f"--screenshot={png}", src.as_uri()],
                   check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print("wrote", png.relative_to(ROOT))

def main():
    tmp = Path(tempfile.mkdtemp(prefix="implode-art-"))
    face = fonts(tmp)
    for name, t in THEMES.items():
        shoot(page(hero(t), 1600, 520, face), 1600, 520, OUT / f"hero-{name}.png", tmp)
        svg, h = leftover(t)
        shoot(page(svg, 1600, h, face), 1600, h, OUT / f"left-{name}.png", tmp)
        shoot(page(scatter(t), 1600, 900, face), 1600, 900, OUT / f"map-{name}.png", tmp)
        svg, h = kinds(t)
        shoot(page(svg, 1600, h, face), 1600, h, OUT / f"kinds-{name}.png", tmp)

if __name__ == "__main__":
    main()
