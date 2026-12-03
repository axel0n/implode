# Implode

**A lossless compressor that beats zstd -22 on size while encoding faster.**

Implode is a Rust engine for general-purpose files. It combines LZ matching with
adaptive entropy coding, page-aware filters, and a chunked container that can also be
used for streaming and seekable browsing.

## Why it is better

![Full corpus size](docs/charts/full-corpus-size.svg)

On our 22-file, ~190 MB corpus, **Neutron is 27,989,849 B** versus zstd -22's
31,037,064 B and zstd -19's 31,184,456 B. It is **10.3 % smaller than -19**, **9.8 %
smaller than -22**, and **faster than both** (109.2 s encode-only vs 110.8 s /
350.5 s).

![Full corpus time](docs/charts/full-corpus-time.svg)

The win is not uniform, but it is concentrated in the data people actually compress:
logs, CSVs, executables, and SQL.

![Size by class](docs/charts/class-delta.svg)

| mode | compressed | encode | what it is for |
|---|---:|---:|---|
| **Fast** | 35,396,932 B | 10.5 s | speed tier |
| **Balanced** | 29,924,109 B | 23.7 s | middle tier; beats zstd -15 at equal time |
| **Neutron** | **27,989,849 B** | 109.2 s | default; beats zstd -19/-22 on size |
| **Hadron** | **24,723,405 B** | 663 s | no-time-budget maximum ratio; CM chunks decode at ~0.5 MB/s |
| **Photon stream** | 29,316,695 B | 374.5 s | bounded-memory streaming |
| **Photon browse** | **28,778,646 B** | 558.7 s | seekable browsing |

![Mode ladder](docs/charts/mode-ladder.svg)

## Photon: browsing without expanding the whole file

Photon keeps the same codec and container. The difference is chunk policy and access:
**stream** uses 3 MiB chunks; **browse** uses 4 MiB chunks and the header chunk table
as a seek index. A 64 KiB range only decodes the chunks it overlaps.

![Photon comparison](docs/charts/photon.svg)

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

Browser comparison UI against Brotli 11, including a Photon web-asset pipeline
(HTML/CSS/JS/JSON/SVG from the local Voidex site), a 594 KB in-browser WASM
decoder, real CM site-pack delivery, fetch+decode speed measurement, and a
service-worker demo:

```powershell
powershell -ExecutionPolicy Bypass -File browser/build.ps1
cd browser
npm install
node server.mjs
# open http://127.0.0.1:4173
```

Everyday commands:

```bash
implode compress file.bin -o file.vdx          # single file
implode cmprs file.bin folder/ -o bundle.vdx   # multi-file bundle
implode decompress bundle.vdx                  # extracts a bundle
implode list bundle.vdx                        # non-interactive entry list
implode extract bundle.vdx path/in/archive -o out  # selective extraction
implode open bundle.vdx                        # interactive archive explorer
implode info bundle.vdx                        # container/mode/sizes/chunks
implode verify bundle.vdx                      # full decode + checksum
implode sec old.zip --verify                   # old.zip -> old.vdx (bundle)
implode compress old.zip                       # same automatic SEC import
implode export-zip old.vdx -o restored.zip     # bundle -> ZIP, with metadata
implode sec old.zip --preserve-container       # byte-identical ZIP inside .vdx
implode sec old.tar.gz --verify                # old.tar.gz -> old.tar.vdx
implode sec old.rar --verify                   # RAR -> browsable bundle (WinRAR)
implode sec old.7z --verify                    # 7z -> browsable bundle (7-Zip)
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

RAR and 7z imports use the installed WinRAR/7-Zip tools; if neither is available, `--preserve-container` still stores the original archive byte-for-byte.

The interactive compressor combines a live progress meter, a byte river, and an entropy map. Multi-file bundles are ordinary `.vdx` payloads with an `IDXB3` entry table. ZIP imports retain per-entry timestamps, external attributes, comments, extra fields, empty directories, and the archive-level comment; `implode export-zip` writes them back. Ordinary files and folder bundles record timestamps too. Custom dictionaries are embedded in the archive, so `verify` and `decompress` work without the original `.dict` file. Use `--preserve-container` when byte-for-byte archive round-tripping matters more than per-entry compression.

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

The Hadron target is **20 % under zstd -22** (≤24,828,284 B): met at 24,723,405 B
(−20.3 %). Hadron also tries the kzx context-mixing backend per chunk and keeps the
smaller payload; CM chunks decode at roughly encode speed, so Hadron is for archives
where size matters more than unpack time.