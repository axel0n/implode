# Implode Engine

A compression engine with the `.vdx` container format, written in Rust. Three modes: **Fast** (speed), **Balanced** (default), **Neutron** (max ratio).

```bash
# Compress
implode compress file.txt

# Decompress
implode decompress file.txt.vdx

# Benchmark against zstd/xz
implode bench --corpus corpus/

# Train a dictionary
implode dict-train corpus/*.txt -o my.dict --id 42
```

---

## Quick Start

```bash
# Build (Rust 1.97+)
cargo build --release --workspace

# Compress a file
./target/release/implode compress README.md -v

# Decompress
./target/release/implode decompress README.md.vdx

# Benchmark on local corpus
./target/release/implode bench --corpus corpus/
```

---

## Modes

| Mode | Speed | Ratio | Best For |
|------|-------|-------|----------|
| **fast** | ~50 MB/s | Good | Real-time, pipelines |
| **balanced** | ~15 MB/s | Better | General purpose (default) |
| **neutron** | ~2 MB/s | Best | Archival, storage |

Levels `0..9` tune effort within each mode (higher = more search, slower).

---

## Features

- **`.vdx` container**: Chunked, dictionary-aware, parallel decode, xxHash64 integrity
- **Three LZ parsers**: Greedy (fast), Lazy (balanced), Optimal DP (neutron)
- **LDM (Long Distance Matching)**: Finds matches beyond window on large inputs
- **rANS entropy coding**: Table-based, branch-light, SIMD-ready
- **Built-in dictionaries**: `text` (code), `prose` (docs) — 64 KiB each
- **Dictionary training**: `implode dict-train` from your corpus
- **Byte-delta filter**: For smooth data (audio PCM, sensor logs)
- **Passthrough detection**: JPEG/PNG/MP4/ZIP wrapped without recompression
- **Round-trip verification**: On by default (`--no-verify` to disable)
- **Microsecond benchmarking**: `implode bench` vs zstd/xz with markdown/CSV output

---

## Benchmarks (2026-09-26, Ryzen 7950X, zstd 1.5.6, xz 5.8.4)

| Corpus | Best Tool | Implode Best | Gap |
|--------|-----------|--------------|-----|
| **Text** (1.8 MiB) | xz/-9e 0.095 | **Balanced 0.125** | +31% |
| **Repetitive** (2.8 MiB) | xz/-6 0.008 | Fast 0.028 | 3.7× |
| **Incompressible** (200 KiB) | zstd/1 1.000 | All 1.001 | ~0% |

> **Note**: Balanced mode **ties zstd/3 on text** (0.1246 vs 0.1243). Neutron fixed from 0.64 → 0.029 on repetitive data. Speed is 5-10× slower than zstd; see [BENCHMARKS.md](BENCHMARKS.md) for roadmap.

---

## Dictionary Training

```bash
# Train from text files (one file = one document)
implode dict-train corpus/*.txt -o custom.dict --id 42 --size 65536

# Use with compression
implode compress file.txt --dict custom.dict

# Built-ins
implode compress file.txt --dict text   # code/config
implode compress file.txt --dict prose  # docs/markdown
```

---

## Format

See [FORMAT.md](FORMAT.md) for byte-level specification.

Key points:
- Magic: `VDX1`
- Chunked (2/4/8 MiB per mode)
- 5 rANS streams per chunk (Flag, Literal, Length, Offset, Offset-Low)
- xxHash64 checksum
- Dictionary fingerprint in TLV

---

## Development

```bash
# Run all tests
cargo test --workspace --release

# Run benchmarks
cargo test --release -p implode-core --lib bench

# Format
cargo fmt --all
```

### Project Structure

```
implode/
├── implode-core/      # Library (LZ, rANS, format, pipelines)
├── implode-cli/       # CLI binary
├── corpus/            # Benchmark corpora (gitignored)
├── .tools/            # zstd.exe, xz.exe (gitignored)
├── FORMAT.md          # Format specification
├── DECISIONS.md       # Design rationale
├── BENCHMARKS.md      # Append-only benchmark log
└── README.md          # This file
```

---

## License

MIT OR Apache-2.0