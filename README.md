# Implode Engine

A compression engine with the `.vdx` container format, written in Rust. Four batch modes:
**Fast**, **Balanced**, **Neutron** (default), and **Hadron**; plus **Photon** with
`stream` and `browse` profiles for bounded-memory streaming and seekable browsing.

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

| Mode | Encode | Ratio | Best For |
|------|--------|-------|----------|
| **fast** | fastest | lowest | Interactive / latency-sensitive work |
| **balanced** | fast | middle | Everyday use when Fast is not enough |
| **neutron** | production | high | Default; replaces the old Balanced point |
| **hadron** | no time budget | highest | Archival / offline; target 20 % under zstd -22 |
| **photon-stream** | bounded memory | balanced | Sequential streaming / low startup |
| **photon-browse** | chunked | balanced | Seekable browsing / range access |

Levels `0..9` tune effort within each mode (higher = more search, slower). Neutron defaults
to L4, Balanced to L2, Hadron to L2. Neutron uses the optimal-DP parser; Balanced/Fast use
lazy parsing at their default levels. Measured encode throughput depends on threads and
data: the T1 corpus below takes a few seconds per 8 MiB file on 12 threads, not tens of
MB/s per core.

Current tier points (22-file corpus):
**Fast 35,412,292 B / 11.2 s**, **Balanced 30,035,295 B / 26.3 s**,
**Neutron 27,992,411 B / 176.8 s**, **Hadron 27,934,141 B / 259.7 s**.
Balanced beats zstd -15 at equal time. Fast beats zstd -9 on size but is still slower;
zstd -12 dominates it at equal time.

---

## Photon

Photon is the streaming/browsing profile of the same container:

- `--mode photon-stream` writes 3 MiB independent chunks for bounded-memory sequential
  decode and low startup.
- `--mode photon-browse` writes 4 MiB chunks; the container chunk table is the seek
  index.

Browse without expanding the whole file:

```bash
implode compress big.bin -m photon-browse -o big.vdx
implode decompress big.vdx --offset 1048576 --length 65536 -o preview.bin
```

The library API is `implode_core::photon::PhotonFile`: `open`, `chunk`, `range`,
`read_all`. It seeks directly to the chunk payloads covering a requested byte range.

On the 22-file corpus, **photon-browse is 28,833,933 B** — slightly smaller than
xz -9e (28,878,252) and Brotli 11 (29,558,676), and 7.5 % smaller than zstd -19.
A 64 KiB range on enwik8 takes ~84 ms in-process; zstd -19 takes ~112 ms just to
decode the whole file. `photon-stream` is the lower-latency profile (29.37 MB,
1.2 s corpus decode, ~70 ms for a 64 KiB enwik8 range) for bounded-memory sequential
use. Brotli/zstd still have faster full-file decode; Photon's win is seekable access at
a competitive size, and both profiles now out-decode xz.

---

## Features

- **`.vdx` container**: Chunked, dictionary-aware, parallel decode, xxHash64 integrity
- **Three LZ parsers**: Greedy/Lazy (Fast/Balanced), Optimal DP (Neutron/Hadron)
- **LDM (Long Distance Matching)**: Finds matches beyond window on large inputs
- **Per-chunk entropy trials**: rANS/Huffman and adaptive range coding (class, mix, mix3)
  for literals; rANS vs adaptive for length/offset; smallest payload wins
- **Built-in dictionaries**: `text` (code), `prose` (docs) — 64 KiB each
- **Dictionary training**: `implode dict-train` from your corpus
- **Byte-delta filter**: For smooth data (audio PCM, sensor logs)
- **Passthrough detection**: JPEG/PNG/MP4/ZIP wrapped without recompression
- **Round-trip verification**: On by default (`--no-verify` to disable)
- **Microsecond benchmarking**: `implode bench` vs zstd/xz with markdown/CSV output

---

## Benchmarks (2026-10-29, Neutron L4 / Hadron L2, no dict, zstd 1.5.6)

T1: 14 pinned 8 MiB slices, `-j0`, 12 logical CPUs.

| | bytes | wall |
|---|---:|---:|
| **implode Neutron L4** | **10,235,817** | **66.3 s** |
| **implode Hadron L2** | **10,229,400** | **90.0 s** |
| zstd -19 | 11,230,315 | 38.7 s |
| zstd -22 --long=27 | 11,223,108 | 57.6 s |

**Neutron is 8.9 % smaller than both zstd points**; Hadron is 8.9 % smaller and
still faster than zstd -22 on the full corpus. Neutron is the production point;
Hadron is the no-time-budget mode. Fast/Balanced have measured points; Fast still
needs encoder-speed work to beat zstd -9 on time.

On the **full 22-file corpus**, Neutron is **27,992,411 B / 176.8 s verified**
(−10.24 % vs z19, −9.80 % vs z22). Hadron is **27,934,141 B / 259.7 s verified**
(−10.42 % / −9.99 %). Hadron’s target is **20 % under zstd -22** (≤24,828,284 B)
and a direct xz -9e comparison; the target is not met yet.

Whole files (enwik8 10 MB, owid-energy, apache, sourcetree):

| | bytes | wall |
|---|---:|---:|
| **implode** | **4,935,859** | **30.3 s** |
| zstd -19 | 5,324,033 | 23.4 s |
| zstd -22 --long=27 | 5,319,799 | 39.2 s |

`owid-energy` is −15.2 % and `apache.log` −18.9 %; `enwik8` is **−0.6 %** and
`sourcetree.tar` **+2.9 %**. Decode is still the gap: enwik8 ~66 MB/s vs zstd ~91,
CSV ~42 vs ~230, logs ~162 vs ~208.

> Number history and the per-file tables live in [BENCHMARKS.md](BENCHMARKS.md); the
> product scorecard and caveats are in [SCORECARD.md](SCORECARD.md). The hard mission
> criteria are in [prompt.md](prompt.md).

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
`FORMAT_VERSION = 2`) and `implode-core/src/pipeline/generic.rs` (chunk payload versions
v1–v21; v20/v21 are the experimental FSE literal backends, off by default). Backward
compatibility is a hard invariant — older files must always decode.
The normative description is [`docs/FORMAT.md`](docs/FORMAT.md).

Key points:
- Magic: `VDX1`; compact `vx` header for tiny single-chunk files
- One chunk up to 32 MiB by default, parsed in 64 KiB-aligned windows; larger inputs are
  chunked (the old `--max-speed` plan is still available)
- Six symbol streams per chunk: Flag, Literal, Length-new, Length-rep, Offset,
  Offset-low, plus raw extra bits (chunk v1 had a single Length stream; all versions
  decode)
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