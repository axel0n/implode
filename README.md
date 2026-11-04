# Implode

**A lossless compressor that beats zstd -22 on size while encoding faster.**

Implode is a Rust engine for general-purpose files. It combines LZ matching with
adaptive entropy coding, page-aware filters, and a chunked container that can also be
used for streaming and seekable browsing.

## Why it is better

![Full corpus size](https://files.catbox.moe/6448tp.jpg)

On our 22-file, ~190 MB corpus, **Neutron is 27,939,313 B** versus zstd -22's
31,035,355 B and zstd -19's 31,184,456 B. It is **10.4 % smaller than -19**, **10.0 %
smaller than -22**, and still **faster than both** (176.8 s verified vs 180.3 s /
353.0 s).

![Full corpus time](https://files.catbox.moe/e1fe0k.jpg)

The win is not uniform, but it is concentrated in the data people actually compress:
logs, CSVs, executables, and SQL.

![Size by class](https://files.catbox.moe/d7o9ko.jpg)

| mode | compressed | encode | what it is for |
|---|---:|---:|---|
| **Fast** | 35,412,292 B | 11.2 s | speed tier |
| **Balanced** | 30,035,295 B | 26.3 s | middle tier; beats zstd -15 at equal time |
| **Neutron** | **27,939,313 B** | 176.8 s | default; beats zstd -19/-22 |
| **Hadron** | **27,934,141 B** | 259.7 s | no-time-budget maximum ratio |
| **Photon stream** | 29,371,116 B | 286 s | bounded-memory streaming |
| **Photon browse** | **28,833,933 B** | 407 s | seekable browsing |

![Mode ladder](https://files.catbox.moe/g1ik50.jpg)

## Photon: browsing without expanding the whole file

Photon keeps the same codec and container. The difference is chunk policy and access:
**stream** uses 3 MiB chunks; **browse** uses 4 MiB chunks and the header chunk table
as a seek index. A 64 KiB range only decodes the chunks it overlaps.

![Photon comparison](https://files.catbox.moe/8ow6cw.jpg)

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

## Standalone CLI

The CLI does not need Voidex, a DLL, a daemon, or an installation directory.

```bash
cargo build --release -p implode-cli
target/release/implode --help
```

Install it on your user PATH:

```powershell
# Windows
powershell -ExecutionPolicy Bypass -File scripts/install-cli.ps1
```

```sh
# Linux/macOS
sh scripts/install-cli.sh
```

Or build a portable release zip:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package-cli.ps1
```

The available npm package is **`implode-cli`** (the bare `implode` npm name is occupied). It installs the command as `implode`:

```bash
npm install -g implode-cli
implode --help
```

Build a local npm tarball with:

```powershell
powershell -ExecutionPolicy Bypass -File scripts/package-npm.ps1
```

Everyday commands:

```bash
implode compress file.bin -o file.vdx          # single file
implode cmprs file.bin folder/ -o bundle.vdx   # multi-file bundle
implode decompress bundle.vdx                  # extracts a bundle
implode open bundle.vdx                        # interactive archive explorer
implode info bundle.vdx                        # container/mode/sizes/chunks
implode verify bundle.vdx                      # full decode + checksum
implode sec old.zip --verify                   # old.zip -> old.vdx (bundle)
implode compress old.zip                       # same automatic SEC import
implode sec old.tar.gz --verify                # old.tar.gz -> old.tar.vdx
implode recompress old.tar.gz -o new.tar.zst -c zstd --verify  # archive -> archive
implode run --benchmrk                         # 22-case benchmark
```

Interactive console:

```bash
implode
```

```text
implode ▸ cmprs holiday-photos/ --neutron
implode ▸ dc holiday.vdx
implode ▸ open holiday.vdx
implode ▸ run --benchmrk
```

The interactive compressor combines a live progress meter, a byte river, and an entropy map. Multi-file bundles are ordinary `.vdx` payloads with an `IDXB1` entry table.

## Quick start

```bash
cargo build --release
target/release/implode compress file.bin -o file.vdx          # Neutron, default
target/release/implode decompress file.vdx -o file.bin
target/release/implode info file.vdx
target/release/implode verify file.vdx
```

## Measurement notes

22 pinned files: 19 structured + 3 text, whole files, `-j0`, Balanced/Neutron/etc. at
their default levels, no dictionary, zstd `-T12`. Sizes are deterministic; wall times
are process wall and vary with host load. Full per-file data and history live in
[BENCHMARKS.md](BENCHMARKS.md) and [SCORECARD.md](SCORECARD.md).

The Hadron target is **20 % under zstd -22**; the current measured margin is ~10 %, so
that target is not claimed yet.
