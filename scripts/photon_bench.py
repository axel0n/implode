#!/usr/bin/env python3
"""Photon benchmark: ratio, full decode, and random-range cost against real rivals.

This is intentionally independent of the batch scorecard: Photon is judged on access
patterns as well as bytes. Brotli/gzip/LZ4 run in-process through their Python C
extensions; zstd/xz run through their CLIs.

Usage:
  python scripts/photon_bench.py --implode target-dev/release/implode.exe
  python scripts/photon_bench.py --files corpus-pinned/text/enwik8-10m.bin \
      corpus-pinned/structured/logs/hdfs.log --range 65536
"""
from __future__ import annotations

import argparse
import gzip
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

try:
    import brotli
except ImportError:
    brotli = None
try:
    import lz4.frame
except ImportError:
    lz4 = None

ROOT = Path(__file__).resolve().parent.parent
ZSTD = ROOT / ".tools" / "zstd" / "zstd-v1.5.6-win64" / "zstd.exe"
XZ = ROOT / ".tools" / "xz" / "bin_x86-64" / "xz.exe"
PHOTON_RANGE = ROOT / "target-dev" / "release" / "examples" / "photon_range.exe"
PHOTON_DECODE = ROOT / "target-dev" / "release" / "examples" / "photon_decode.exe"


def corpus_files() -> list[Path]:
    files = sorted((ROOT / "corpus-pinned" / "structured").rglob("*"))
    files = [p for p in files if p.is_file() and p.name != "MANIFEST"]
    text = sorted((ROOT / "corpus-pinned" / "text").glob("*"))
    return [p for p in files + text if p.is_file() and p.name != "MANIFEST" and p.stat().st_size > 0]


def timed(fn):
    t = time.perf_counter()
    value = fn()
    return value, time.perf_counter() - t


def run(cmd: list[str]) -> None:
    subprocess.run(cmd, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def read_bytes(path: Path) -> bytes:
    return path.read_bytes()


def compress_implode(binary: Path, src: Path, mode: str, out: Path) -> tuple[int, float]:
    size, secs = timed(
        lambda: run([str(binary), "compress", str(src), "-o", str(out), "-m", mode,
                     "--dict", "none", "-j", "0", "--no-verify"])
    )
    return out.stat().st_size, secs


def decode_implode(binary: Path, src: Path, out: Path) -> tuple[int, float]:
    secs = timed(
        lambda: run([str(binary), "decompress", str(src), "-o", str(out), "-j", "0"])
    )[1]
    return out.stat().st_size, secs


def range_implode(
    binary: Path, src: Path, offset: int, length: int, out: Path
) -> tuple[int, float]:
    secs = timed(
        lambda: run(
            [
                str(binary),
                "decompress",
                str(src),
                "-o",
                str(out),
                "--offset",
                str(offset),
                "--length",
                str(length),
            ]
        )
    )[1]
    return out.stat().st_size, secs


def decode_api_seconds(vdx: Path) -> float | None:
    if not PHOTON_DECODE.exists():
        return None
    p = subprocess.run(
        [str(PHOTON_DECODE), str(vdx), "3"],
        check=True,
        capture_output=True,
        text=True,
    )
    for token in p.stdout.split():
        if token.startswith("avg_ms="):
            return float(token.split("=", 1)[1]) / 1000.0
    return None


def range_api_seconds(vdx: Path, offset: int, length: int) -> float | None:
    """In-process range latency from the Rust example, excluding process spawn."""
    if not PHOTON_RANGE.exists():
        return None
    p = subprocess.run(
        [str(PHOTON_RANGE), str(vdx), str(offset), str(length), "5"],
        check=True,
        capture_output=True,
        text=True,
    )
    for token in p.stdout.split():
        if token.startswith("avg_ms="):
            return float(token.split("=", 1)[1]) / 1000.0
    return None


def zstd_compress(src: Path, level: int, out: Path) -> tuple[int, float]:
    t = time.perf_counter()
    cmd = [str(ZSTD), "-q", "-f", f"-{level}", "-T12"]
    if level >= 20:
        cmd += ["--ultra", "--long=27"]
    run(cmd + [str(src), "-o", str(out)])
    return out.stat().st_size, time.perf_counter() - t


def xz_compress(src: Path, preset: int, out: Path) -> tuple[int, float]:
    t = time.perf_counter()
    with out.open("wb") as f:
        subprocess.run(
            [str(XZ), "-q", "-c", f"-{preset}e", "-T12", str(src)],
            check=True,
            stdout=f,
            stderr=subprocess.DEVNULL,
        )
    return out.stat().st_size, time.perf_counter() - t


def zstd_decompress(src: Path, out: Path) -> tuple[int, float]:
    secs = timed(lambda: run([str(ZSTD), "-q", "-d", "-f", str(src), "-o", str(out)]))[1]
    return out.stat().st_size, secs


def xz_decompress(src: Path, out: Path) -> tuple[int, float]:
    t = time.perf_counter()
    with out.open("wb") as f:
        subprocess.run(
            [str(XZ), "-q", "-d", "-c", str(src)],
            check=True,
            stdout=f,
            stderr=subprocess.DEVNULL,
        )
    return out.stat().st_size, time.perf_counter() - t


def py_compress(data: bytes, which: str) -> tuple[bytes, float]:
    if which == "brotli":
        assert brotli is not None
        return timed(lambda: brotli.compress(data, quality=11))
    if which == "gzip":
        return timed(lambda: gzip.compress(data, compresslevel=9))
    assert lz4 is not None
    return timed(lambda: lz4.frame.compress(data, compression_level=1))


def py_decompress(blob: bytes, which: str) -> tuple[bytes, float]:
    if which == "brotli":
        return timed(lambda: brotli.decompress(blob))
    if which == "gzip":
        return timed(lambda: gzip.decompress(blob))
    return timed(lambda: lz4.frame.decompress(blob))


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--implode", default=str(ROOT / "target-dev" / "release" / "implode.exe"))
    ap.add_argument("--files", nargs="*")
    ap.add_argument("--range", type=int, default=65536)
    ap.add_argument("--no-xz", action="store_true")
    ap.add_argument("--only-photon", action="store_true")
    ap.add_argument("--only-mode", choices=["photon-stream", "photon-browse"])
    args = ap.parse_args()
    binary = Path(args.implode)
    if not binary.exists():
        print(f"missing implode binary: {binary}", file=sys.stderr)
        return 2
    files = [Path(f) for f in args.files] if args.files else corpus_files()
    rows = []

    with tempfile.TemporaryDirectory(prefix="photon-bench-") as td:
        td = Path(td)
        for src in files:
            data = read_bytes(src)
            if not data:
                continue
            path = src.name
            roff = len(data) // 2
            rlen = min(args.range, max(1, len(data) - roff))
            modes = (
                (args.only_mode,)
                if args.only_mode
                else ("photon-stream", "photon-browse")
            )
            for mode in modes:
                out = td / f"{path}.{mode}.vdx"
                size, enc = compress_implode(binary, src, mode, out)
                dec_out = td / f"{path}.{mode}.out"
                _, dec_cli = decode_implode(binary, out, dec_out)
                dec = decode_api_seconds(out)
                if dec is None:
                    dec = dec_cli
                r_out = td / f"{path}.{mode}.range"
                rbytes, rsec_cli = range_implode(binary, out, roff, rlen, r_out)
                assert rbytes == rlen
                rsec = range_api_seconds(out, roff, rlen)
                if rsec is None:
                    rsec = rsec_cli
                rows.append((path, mode, size, enc, dec, rsec, "yes"))
            if args.only_photon:
                print(f"done {path}", file=sys.stderr)
                continue
            for level in (15, 19, 22):
                out = td / f"{path}.z{level}"
                size, enc = zstd_compress(src, level, out)
                dec_out = td / f"{path}.z{level}.out"
                _, dec = zstd_decompress(out, dec_out)
                rows.append((path, f"zstd-{level}", size, enc, dec, dec, "no"))
            if not args.no_xz:
                out = td / f"{path}.xz"
                size, enc = xz_compress(src, 9, out)
                dec_out = td / f"{path}.xz.out"
                _, dec = xz_decompress(out, dec_out)
                rows.append((path, "xz-9e", size, enc, dec, dec, "no"))
            for which, label in (("brotli", "brotli-11"), ("gzip", "gzip-9"), ("lz4", "lz4-frame")):
                blob, enc = py_compress(data, which)
                back, dec = py_decompress(blob, which)
                assert back == data
                rows.append((path, label, len(blob), enc, dec, dec, "no"))
            print(f"done {path}", file=sys.stderr)

    out = Path("photon-bench.csv")
    with out.open("w", encoding="utf-8", newline="\n") as f:
        f.write("file,codec,bytes,encode_s,decode_s,range_s,seekable\n")
        for r in rows:
            f.write(
                f"{r[0]},{r[1]},{r[2]},{r[3]:.6f},{r[4]:.6f},{r[5]:.6f},{r[6]}\n"
            )
    print(f"wrote {out} ({len(rows)} rows)")
    print("codec,total_bytes,encode_s,decode_s,range_s")
    totals: dict[str, list[float]] = {}
    for _, codec, n, enc, dec, rng, _ in rows:
        t = totals.setdefault(codec, [0.0, 0.0, 0.0, 0.0])
        t[0] += n
        t[1] += enc
        t[2] += dec
        t[3] += rng
    for codec, (n, enc, dec, rng) in sorted(totals.items()):
        print(f"{codec},{int(n)},{enc:.1f},{dec:.1f},{rng:.1f}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
