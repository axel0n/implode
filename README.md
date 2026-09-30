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

## Benchmarks (2026-09-30, level 0, zstd 1.5.6, xz 5.8.4)

| Corpus | Implode fast | Implode balanced | Implode neutron | Best competitor |
|--------|-------------|------------------|-----------------|-----------------|
| **Text** (1.8 MiB) | 0.1357 | **0.1229** | 0.1134 | xz/-9e 0.0949 |
| **Repetitive** (2.8 MiB) | 0.0200 | 0.0220 | 0.0186 | xz/-6 0.0077 |
| **Incompressible** (200 KiB) | 1.0006 | 1.0006 | 1.0006 | zstd/1 1.0001 |

> **Status**: Balanced text **beats zstd/3** (0.1229 vs 0.1243). Compress speed is ~2×
> zstd/3 for fast, ~3× for balanced. The active goals and the hard "do not stop" criteria
> live in [prompt.md](prompt.md); every measured run is logged in
> [BENCHMARKS.md](BENCHMARKS.md).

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

The `.vdx` wire format is defined by the code: `implode-core/src/format.rs` (container,
`FORMAT_VERSION = 1`) and `implode-core/src/pipeline/generic.rs` (chunk payload versions
v1–v4). Backward compatibility is a hard invariant — older files must always decode.

Key points:
- Magic: `VDX1`
- Chunked (2/4/8 MiB per mode)
- rANS symbol streams per chunk: Flag, Literal, Length-new, Length-rep, Offset, Offset-low
  (chunk v1 had a single Length stream; all versions decode)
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
├── implode-core/      # Library (LZ, rANS, format, pipelines, built-in dicts)
├── implode-cli/       # CLI binary
├── corpus/*/all.bin   # Pinned benchmark blobs (committed; identical on every clone)
├── .tools/            # zstd.exe, xz.exe (gitignored; optional, PATH fallback)
├── prompt.md          # Agent mission + hard stop criteria (read first)
├── IDEAS.md           # Idea tracker (TODO/DOING/DONE/WONT + log)
├── DECISIONS.md       # Design rationale / settled decisions
├── BENCHMARKS.md      # Append-only benchmark log
└── README.md          # This file
```

---

## Continue on Another Machine

The repo is self-contained: state, corpus, and dictionaries all travel in git. On a fresh
machine:

```bash
git clone https://github.com/portal112/implode-engine.git
cd implode-engine
rustup toolchain install stable                  # Rust 1.75+ (developed on 1.97.1)
cargo build --release --workspace
cargo test --workspace --release                 # expect all green
# optional competitor tools (bench falls back to PATH if absent):
#   Windows: winget install zstd xz    macOS: brew install zstd xz    Linux: apt install zstd xz
target/release/implode bench --corpus . --modes fast --modes balanced --modes neutron --level 0
```

Then read [`prompt.md`](prompt.md): its **§0 HANDOFF** block states the current HEAD,
criteria status, and next actions; **§1** has the authoritative benchmark baselines; **§2**
has the hard stop criteria. Resume the top open lever in §5.

Working agreement (enforced by `prompt.md` §9): every change is a small, green, committed
unit that updates `IDEAS.md` + `BENCHMARKS.md` + `DECISIONS.md` + the HANDOFF block, and is
pushed with `git push origin master` before you leave the machine.

---

## License

MIT OR Apache-2.0