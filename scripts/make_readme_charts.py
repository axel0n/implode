#!/usr/bin/env python3
"""Generate the small SVG charts used by README.md. No plotting dependencies."""

from pathlib import Path

OUT = Path("docs/charts")
OUT.mkdir(parents=True, exist_ok=True)

GREEN = "#16a34a"
GREEN_DARK = "#0f7a37"
ORANGE = "#f59e0b"
ORANGE_DARK = "#c27606"
BLUE = "#2563eb"
GRAY = "#64748b"
RED = "#dc2626"
INK = "#0f172a"
MUTED = "#64748b"
GRID = "#e2e8f0"


def esc(s: str) -> str:
    return s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def bars(title, subtitle, rows, width=940, label_w=210, value_fmt="{:.1f}"):
    bar_x = label_w + 16
    bar_w = width - bar_x - 90
    row_h = 42
    top = 92
    height = top + row_h * len(rows) + 34
    vmax = max(r[1] for r in rows) * 1.08
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" font-family="Inter, Segoe UI, sans-serif">',
        f'<rect width="{width}" height="{height}" fill="white"/>',
        f'<text x="28" y="38" font-size="24" font-weight="700" fill="{INK}">{esc(title)}</text>',
        f'<text x="28" y="64" font-size="14" fill="{MUTED}">{esc(subtitle)}</text>',
    ]
    for i in range(6):
        x = bar_x + bar_w * i / 5
        parts.append(f'<line x1="{x:.1f}" y1="{top-12}" x2="{x:.1f}" y2="{height-24}" stroke="{GRID}"/>')
        val = vmax * i / 5
        parts.append(f'<text x="{x:.1f}" y="{height-6}" font-size="11" text-anchor="middle" fill="{MUTED}">{value_fmt.format(val)}</text>')
    for i, (label, value, color) in enumerate(rows):
        y = top + i * row_h
        w = bar_w * value / vmax
        parts.append(f'<text x="{label_w}" y="{y+20}" font-size="14" text-anchor="end" fill="{INK}">{esc(label)}</text>')
        parts.append(f'<rect x="{bar_x}" y="{y+5}" width="{w:.1f}" height="22" rx="4" fill="{color}"/>')
        parts.append(f'<text x="{bar_x+w+8:.1f}" y="{y+21}" font-size="13" font-weight="600" fill="{INK}">{value_fmt.format(value)}</text>')
    parts.append("</svg>")
    return "\n".join(parts)


def delta_bars(title, subtitle, rows, width=940):
    label_w = 130
    bar_x = label_w + 24
    bar_w = width - bar_x - 80
    row_h = 38
    top = 92
    height = top + row_h * len(rows) + 36
    vmax = max(abs(v) for _, v in rows) * 1.25
    mid = bar_x + bar_w / 2
    half = bar_w / 2
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" '
        f'viewBox="0 0 {width} {height}" font-family="Inter, Segoe UI, sans-serif">',
        f'<rect width="{width}" height="{height}" fill="white"/>',
        f'<text x="28" y="38" font-size="24" font-weight="700" fill="{INK}">{esc(title)}</text>',
        f'<text x="28" y="64" font-size="14" fill="{MUTED}">{esc(subtitle)}</text>',
        f'<line x1="{mid:.1f}" y1="{top-14}" x2="{mid:.1f}" y2="{height-24}" stroke="{GRAY}"/>',
        f'<text x="{mid-half:.1f}" y="{height-6}" font-size="11" text-anchor="middle" fill="{MUTED}">-25%</text>',
        f'<text x="{mid:.1f}" y="{height-6}" font-size="11" text-anchor="middle" fill="{MUTED}">0</text>',
        f'<text x="{mid+half:.1f}" y="{height-6}" font-size="11" text-anchor="middle" fill="{MUTED}">+5%</text>',
    ]
    for i, (label, value) in enumerate(rows):
        y = top + i * row_h
        w = half * abs(value) / vmax
        color = GREEN if value < 0 else RED
        x = mid - w if value < 0 else mid
        parts.append(f'<text x="{label_w}" y="{y+20}" font-size="14" text-anchor="end" fill="{INK}">{esc(label)}</text>')
        parts.append(f'<rect x="{x:.1f}" y="{y+5}" width="{w:.1f}" height="20" rx="3" fill="{color}"/>')
        tx = x - 8 if value < 0 else x + w + 8
        anchor = "end" if value < 0 else "start"
        parts.append(f'<text x="{tx:.1f}" y="{y+20}" font-size="12" font-weight="600" text-anchor="{anchor}" fill="{INK}">{value:+.1f}%</text>')
    parts.append("</svg>")
    return "\n".join(parts)


def photon_chart(width=940):
    height = 360
    left_x, left_w = 230, 560
    top = 96
    sizes = [
        ("photon-browse", 28.834, GREEN),
        ("xz -9e", 28.878, GRAY),
        ("Brotli 11", 29.559, BLUE),
        ("zstd -19", 31.184, ORANGE),
    ]
    ranges = [
        ("photon-browse", 1.4, GREEN),
        ("zstd -19", 1.0, ORANGE),
        ("xz -9e", 1.6, GRAY),
        ("Brotli 11", 0.5, BLUE),
    ]
    parts = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}" font-family="Inter, Segoe UI, sans-serif">',
        f'<rect width="{width}" height="{height}" fill="white"/>',
        f'<text x="28" y="38" font-size="24" font-weight="700" fill="{INK}">Photon: smaller than the field, faster ranges than xz</text>',
        f'<text x="28" y="64" font-size="14" fill="{MUTED}">22-file corpus. Range = 64 KiB request; competitors must full-decode.</text>',
        f'<text x="28" y="100" font-size="15" font-weight="700" fill="{INK}">Compressed size (MB)</text>',
        f'<text x="500" y="100" font-size="15" font-weight="700" fill="{INK}">Range/full-decode time (s)</text>',
    ]
    max_size = 33.0
    max_time = 2.0
    for i, (label, value, color) in enumerate(sizes):
        y = 126 + i * 46
        w = 360 * value / max_size
        parts.append(f'<text x="200" y="{y+19}" font-size="13" text-anchor="end" fill="{INK}">{esc(label)}</text>')
        parts.append(f'<rect x="214" y="{y+4}" width="{w:.1f}" height="22" rx="4" fill="{color}"/>')
        parts.append(f'<text x="{214+w+8:.1f}" y="{y+20}" font-size="12" font-weight="600" fill="{INK}">{value:.2f}</text>')
    for i, (label, value, color) in enumerate(ranges):
        y = 126 + i * 46
        w = 260 * value / max_time
        parts.append(f'<text x="670" y="{y+19}" font-size="13" text-anchor="end" fill="{INK}">{esc(label)}</text>')
        parts.append(f'<rect x="684" y="{y+4}" width="{w:.1f}" height="22" rx="4" fill="{color}"/>')
        parts.append(f'<text x="{684+w+8:.1f}" y="{y+20}" font-size="12" font-weight="600" fill="{INK}">{value:.1f}</text>')
    parts.append("</svg>")
    return "\n".join(parts)


charts = {
    "full-corpus-size.svg": bars(
        "Smaller than zstd -22 on the full corpus",
        "22 files, 190 MB, shipped settings, no dictionary. Lower is better.",
        [
            ("Hadron", 27.934, GREEN_DARK),
            ("Neutron", 27.992, GREEN),
            ("xz -9e", 28.878, GRAY),
            ("Brotli 11", 29.559, BLUE),
            ("zstd -22", 31.035, ORANGE_DARK),
            ("zstd -19", 31.184, ORANGE),
        ],
    ),
    "full-corpus-time.svg": bars(
        "And it is faster than zstd -22",
        "Encode wall time, seconds. Lower is better.",
        [
            ("Neutron", 176.8, GREEN),
            ("zstd -19", 180.3, ORANGE),
            ("Hadron", 259.7, GREEN_DARK),
            ("zstd -22", 353.0, ORANGE_DARK),
        ],
    ),
    "class-delta.svg": delta_bars(
        "Where the win comes from",
        "Neutron size vs zstd -19 by data class. Negative is smaller.",
        [
            ("logs", -22.9),
            ("csv", -17.7),
            ("exe", -7.3),
            ("sql", -10.2),
            ("text", -0.1),
            ("fixed", -0.4),
            ("json", +0.2),
        ],
    ),
    "mode-ladder.svg": bars(
        "One engine, five honest effort points",
        "Compressed size in MB; encode wall time in parentheses.",
        [
            ("Fast (11.2 s)", 35.412, GRAY),
            ("Balanced (26.3 s)", 30.035, BLUE),
            ("Photon stream (286 s)", 29.371, GREEN),
            ("Photon browse (407 s)", 28.834, GREEN_DARK),
            ("Neutron (177 s)", 27.992, GREEN),
            ("Hadron (260 s)", 27.934, GREEN_DARK),
        ],
    ),
    "photon.svg": photon_chart(),
}


def _browser() -> str | None:
    """Find a Chromium browser for SVG -> PNG rendering, if one is installed.

    GitHub renders PNG more reliably than SVG from a README, so the checked-in
    readme images are PNG. SVG stays the source format because it is what this
    script can generate without a plotting dependency.
    """
    import os
    import shutil

    env = os.environ.get("CHROME")
    if env and Path(env).is_file():
        return env
    candidates = [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    ]
    for c in candidates:
        if Path(c).is_file():
            return c
    for name in ("google-chrome", "chromium", "chromium-browser", "microsoft-edge"):
        found = shutil.which(name)
        if found:
            return found
    return None


def render_png(svg: str, png: Path, browser: str) -> bool:
    import re
    import subprocess

    m = re.search(r'width="(\d+)" height="(\d+)"', svg)
    if not m:
        return False
    w, h = int(m.group(1)), int(m.group(2))
    svg_path = png.with_suffix(".svg").resolve()
    url = "file:///" + str(svg_path).replace("\\", "/").lstrip("/")
    cmd = [
        browser,
        "--headless",
        "--disable-gpu",
        "--hide-scrollbars",
        "--force-device-scale-factor=1",
        f"--window-size={w},{h}",
        f"--screenshot={png.resolve()}",
        url,
    ]
    try:
        subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        return png.is_file()
    except (OSError, subprocess.CalledProcessError):
        return False


browser = _browser()
for name, svg in charts.items():
    (OUT / name).write_text(svg, encoding="utf-8", newline="\n")
    png = OUT / name.replace(".svg", ".png")
    jpg = OUT / name.replace(".svg", ".jpg")
    if browser and render_png(svg, png, browser):
        # Re-encode through Pillow so the checked-in assets are plain baseline PNG/JPEG
        # rather than a browser-specific encoder variant. The README uses JPEG because
        # Windows Photos and several Markdown clients are less picky about it.
        try:
            from PIL import Image

            im = Image.open(png).convert("RGB")
            im.save(png, format="PNG", optimize=True)
            im.save(jpg, format="JPEG", quality=92, optimize=True, progressive=False)
            print(f"wrote {OUT / name}, {png} and {jpg}")
        except Exception as e:
            print(f"wrote {OUT / name} and {png} (JPEG conversion skipped: {e})")
    else:
        print(f"wrote {OUT / name} (PNG render skipped: no Chromium browser found)")
