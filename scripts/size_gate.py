#!/usr/bin/env python3
"""Size gate for format v2.

The zstd baseline is measured exactly once and frozen in
``bench/cache/zstd-t1-9.json``. This script never invokes zstd: it re-runs the
encoder against that one snapshot and fails if any file is not strictly smaller.

Usage:
    python scripts/size_gate.py
    python scripts/size_gate.py --level 5 --verify
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()

def default_binary() -> str:
    name = "implode.exe" if os.name == "nt" else "implode"
    return str(Path("target") / "release" / name)

def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--binary", default=default_binary())
    ap.add_argument("--corpus", default="bench/corpus-pinned/slices/t1")
    ap.add_argument("--baseline", default="bench/cache/zstd-t1-9.json")
    ap.add_argument("--mode", default="balanced")
    ap.add_argument("--level", type=int, default=4)
    ap.add_argument("--threads", type=int, default=1)
    ap.add_argument("--verify", action="store_true", help="decode and compare every file")
    args = ap.parse_args()

    binary = Path(args.binary)
    corpus = Path(args.corpus)
    baseline = json.loads(Path(args.baseline).read_text(encoding="utf-8"))
    files = baseline["files"]

    if not binary.exists():
        print(f"binary not found: {binary}", file=sys.stderr)
        return 2
    if not corpus.is_dir():
        print(f"corpus not found: {corpus}", file=sys.stderr)
        return 2

    print(
        f"{'file':<30} {'implode':>10} {'zstd':>10} {'delta':>10} "
        f"{'ms':>8}  result"
    )
    total = 0
    total_z = 0
    total_ms = 0
    failures: list[str] = []

    with tempfile.TemporaryDirectory(prefix="implode-size-gate-") as td:
        tmp = Path(td)
        for name in sorted(files):
            info = files[name]
            src = corpus / name
            if not src.exists():
                print(f"missing corpus file: {src}", file=sys.stderr)
                return 2
            digest = sha256_file(src)
            if digest != info["sha256"]:
                print(f"corpus drift: {name} sha256 mismatch", file=sys.stderr)
                return 2

            out = tmp / "out.vdx"
            t0 = time.perf_counter()
            subprocess.run(
                [
                    str(binary),
                    "compress",
                    str(src),
                    "-o",
                    str(out),
                    "-m",
                    args.mode,
                    "-l",
                    str(args.level),
                    "-j",
                    str(args.threads),
                    "--dict",
                    "none",
                    "--no-verify",
                ],
                check=True,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            ms = (time.perf_counter() - t0) * 1000.0
            size = out.stat().st_size
            zstd = info["bytes"]

            if args.verify:
                restored = tmp / "restored"
                subprocess.run(
                    [
                        str(binary),
                        "decompress",
                        str(out),
                        "-o",
                        str(restored),
                        "-j",
                        str(args.threads),
                    ],
                    check=True,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                )
                if sha256_file(restored) != digest:
                    failures.append(f"{name}: round-trip mismatch")
                    result = "ROUND-TRIP FAIL"
                else:
                    result = "ok"
            else:
                result = "ok"

            delta = (size / zstd - 1.0) * 100.0
            if size >= zstd:
                failures.append(f"{name}: {size} >= {zstd} ({delta:+.2f}%)")
                result = "NOT SMALLER"

            total += size
            total_z += zstd
            total_ms += ms
            print(
                f"{name:<30} {size:>10} {zstd:>10} {delta:>+9.2f}% "
                f"{ms:>8.0f}  {result}"
            )

    total_delta = (total / total_z - 1.0) * 100.0
    print(
        f"{'TOTAL':<30} {total:>10} {total_z:>10} {total_delta:>+9.2f}% "
        f"{total_ms:>8.0f}"
    )
    if failures:
        print("\nsize gate failed:", file=sys.stderr)
        for f in failures:
            print(f"  {f}", file=sys.stderr)
        return 1
    print("\nsize gate passed: every file is strictly smaller than zstd.")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
