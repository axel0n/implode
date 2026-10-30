# Implode

**A lossless compressor that beats zstd -22 on size while encoding faster.**

Implode is a Rust engine for general-purpose files. It combines LZ matching with
adaptive entropy coding, page-aware filters, and a chunked container that can also be
used for streaming and seekable browsing.

## Why it is better

```mermaid
xychart-beta
    title "Full corpus size (MB, lower is better)"
    x-axis ["Hadron", "Neutron", "xz -9e", "Brotli 11", "zstd -22", "zstd -19"]
    y-axis "MB" 26 --> 32
    bar [27.93, 27.99, 28.88, 29.56, 31.04, 31.18]
```

On our 22-file, ~190 MB corpus, **Neutron is 27,992,411 B** versus zstd -22's
31,035,355 B and zstd -19's 31,184,456 B. It is **10.2 % smaller than -19**, **9.8 %
smaller than -22**, and still **faster than both** (176.8 s verified vs 180.3 s /
353.0 s).

```mermaid
xychart-beta
    title "Encode wall time (seconds, lower is better)"
    x-axis ["Neutron", "zstd -19", "Hadron", "zstd -22"]
    y-axis "seconds" 0 --> 370
    bar [176.8, 180.3, 259.7, 353.0]
```

The win is not uniform, but it is concentrated in the data people actually compress:
logs, CSVs, executables, and SQL.

```mermaid
xychart-beta
    title "Neutron size vs zstd -19 by class (% smaller)"
    x-axis ["logs", "csv", "sql", "exe", "text", "json"]
    y-axis "%" 0 --> 25
    bar [22.9, 17.7, 10.2, 7.3, 0.1, 0.2]
```

| mode | compressed | encode | what it is for |
|---|---:|---:|---|
| **Fast** | 35,412,292 B | 11.2 s | speed tier |
| **Balanced** | 30,035,295 B | 26.3 s | middle tier; beats zstd -15 at equal time |
| **Neutron** | **27,992,411 B** | 176.8 s | default; beats zstd -19/-22 |
| **Hadron** | **27,934,141 B** | 259.7 s | no-time-budget maximum ratio |
| **Photon stream** | 29,371,116 B | 286 s | bounded-memory streaming |
| **Photon browse** | **28,833,933 B** | 407 s | seekable browsing |

```mermaid
xychart-beta
    title "Mode ladder (compressed MB, lower is better)"
    x-axis ["Fast", "Balanced", "Photon stream", "Photon browse", "Neutron", "Hadron"]
    y-axis "MB" 25 --> 36
    bar [35.41, 30.04, 29.37, 28.83, 27.99, 27.93]
```

## Photon: browsing without expanding the whole file

Photon keeps the same codec and container. The difference is chunk policy and access:
**stream** uses 3 MiB chunks; **browse** uses 4 MiB chunks and the header chunk table
as a seek index. A 64 KiB range only decodes the chunks it overlaps.

```mermaid
xychart-beta
    title "Photon size (MB, lower is better)"
    x-axis ["photon-browse", "xz -9e", "Brotli 11", "zstd -19"]
    y-axis "MB" 27 --> 32
    bar [28.83, 28.88, 29.56, 31.18]
```

```mermaid
xychart-beta
    title "Range / full-decode time (seconds, lower is better)"
    x-axis ["photon-browse", "xz -9e", "Brotli 11", "zstd -19"]
    y-axis "seconds" 0 --> 2
    bar [1.4, 1.6, 0.5, 1.0]
```

Photon-browse is the **smallest** result in our competitor set, beating xz -9e and
Brotli 11 on size. Both Photon profiles also decode the full corpus faster than xz.
Brotli and zstd still have faster full-file decode; Photon's advantage is seekable
access at a competitive size.

```bash
implode compress big.bin -m photon-browse -o big.vdx
implode decompress big.vdx --offset 1048576 --length 65536 -o preview.bin
```

## How Implode differs from zstd

- **It spends effort on parsing by default.** Neutron runs an optimal dynamic-programming
  parse over match candidates; zstd's fast paths are greedy/lazy. We use the extra search
  where it pays rather than making it a separate slow mode.
- **Adaptive literal coding instead of block Huffman/FSE.** Literals are coded with
  context-indexed adaptive models (class, previous byte, order-2, mixed). The model
  rebuilds from the stream; there are no per-block literal tables to transmit.
- **Content filters are part of the compressor.** CSV column-major transpose, log prefix
  transforms, x86 BCJ, fixed-record handling, and quoted-CSV support turn layouts that
  LZ cannot see into layouts it can. Each is trial-gated per chunk.
- **Long-range matching plus a large-window parse.** LDM reaches beyond the hash-chain
  window; the batch path keeps files in one chunk so history is not cut at 4–8 MiB.
- **Separate effort tiers, one format.** Fast/Balanced/Neutron/Hadron select real
  encoder configurations, not cosmetic labels. Neutron is the measured production point;
  Hadron is the no-time-budget tier.
- **A container built for more than batch compression.** Independent chunks give parallel
  decode and a ready-made seek index for Photon; batch mode still uses one large chunk
  for better ratio.

## Quick start

```bash
cargo build --release
target/release/implode compress file.bin -o file.vdx          # Neutron, default
target/release/implode decompress file.vdx -o file.bin
```

## Measurement notes

22 pinned files: 19 structured + 3 text, whole files, `-j0`, Balanced/Neutron/etc. at
their default levels, no dictionary, zstd `-T12`. Sizes are deterministic; wall times
are process wall and vary with host load. Full per-file data and history live in
[BENCHMARKS.md](BENCHMARKS.md) and [SCORECARD.md](SCORECARD.md).

The Hadron target is **20 % under zstd -22**; the current measured margin is ~10 %, so
that target is not claimed yet.
