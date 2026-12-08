# Changelog

Notable changes, newest first. The container format is defined by
`implode-core/src/format.rs` + `implode-core/src/pipeline/generic.rs` (chunk v1–v15).

## Unreleased

### Speed (round 3)

Full suite vs the previous release, both PGO builds: **compress x0.658, decompress x0.919**,
every output byte-identical. Neutron now compresses the 22 files in 60 s (zstd -19: 98 s).
- Match search stops early once no candidate can beat the current best four, and rejects
  candidates with a one-byte check first. Logs compress about 2x faster.
- Match candidates are found on all cores in 32K-position batches ahead of the serial parse.
- Flags decode on their own thread and stream to the length/offset decoder.

### Decode speed (decode-50 run)

Full 22-file suite, final PGO build vs the previous one: **decompress 3229 -> 2508 ms
(x0.777), compress x0.911**, every output byte-identical.
- Filter undo: CSV transpose + numeric delta fused into one pass, prefix/log/timestamp/x86
  undo in place or with flat buffers, and large chunks undone on up to 8 threads
  (`std::thread::scope`, chunks >= 1 MiB; not bound by `--threads`). Logs 10-34 %, CSVs
  18-27 % faster to decode.
- xxh64 runs on a helper thread while the output is written; chunk payloads are read
  straight into place.
- Count literal model: both next tree nodes are loaded during the current bit's decode.
- PGO profile regenerated on current code with decode-heavy training; `scripts/pgo.ps1` now
  writes the profile where `build-release.ps1` reads it (it wrote to the old path).

### Compression (100-ideas run)

Neutron on the 22-file suite: **27,984,903 -> 24,299,433 B (-13.17 %)**, no file larger,
compress x0.944, decompress x1.020 (same machine, A/B). Kept ideas:
- x86/x64 filter (tag 90): range-checked E8/E9, RIP-relative disp32 to absolute, `.pdata` delta. DLLs -10..-12 %.
- CSV numeric column delta (tag 80) with per-column delta order. owid-co2 -31 %.
- Flag-stream contexts from literal-run length (chunk v25 ext bit 5).
- Count-adaptive literal model + sparse first context (chunk v25 ext bits 2-4).
- Log template extraction (tag 151) with stacked timestamp delta (tag 150). Logs -10..-50 %.
- Faster filter undo (CSV transpose, numeric delta, x86): decode speed back under the old baseline.
Older files decode unchanged; files using the new tags/ext bits need this version.

- Record offsets (chunk v25 ext bit 6): fixed-stride newline records code a distance as
  record count + column remainder (column-bucket context), and the optimal parse prices it
  that way. Trialled per chunk. ghcn-centralpark.dly 512,068 -> 455,204 B (-11.1 %); every
  other suite file byte-identical.

### Format

- **Container format 3.** The xxh64 checksum is seeded from a fixed quote
  (`implode-core/src/quote.rs`); compact headers use magic `vy`. Format 2 files (`vx`,
  unseeded) still decode. Short files report a typed `Truncated { have, need }` error.

### Decode speed

- **`--fast-decode` is a new chunk backend (tag 4), not just smaller chunks.** Same
  parser, table-driven entropy: four-stream Huffman literals with up to 16 clustered
  previous-literal contexts, Huffman literal-run/length/offset codes, 8 MiB chunks that
  decode in parallel. The parse prices literals order-0, hashes 4 bytes (short matches
  pay off when literals are not context-coded) and refits once. 81 MB mixed file (DLLs,
  text, CSV, JSON), 12 threads, wall clock including the write: 24,104,492 B / 197 ms
  vs neutron 22,873,497 B / 652 ms and WinRAR 7.11 -m5 23,244,062 B / 453 ms. Older
  decoders reject the tag cleanly. Golden: `fast_neutron_text256k.vdx`.
- **Streaming decode pipeline.** Chunks decode up to `workers + 2` ahead while finished
  ones are hashed and written in order, instead of lockstep windows.
- **Bundles extract straight to disk.** `decompress`/`extract` parse the bundle as it
  streams out of the decoder and write each file directly; no temp file, no full copy in
  RAM. 159 MB folder: 1.85 -> 1.20 s.

### Removed

- **`photon-stream` and `photon-browse` modes**, `decompress --offset/--length` and
  `implode_core::photon`. Old files still decode (mode tags 4/5 read as Neutron).
- **Browser comparison UI** (`browser/`), its WASM decoder and the `photon-web` CM
  site-pack codec. They existed for the Photon web-asset experiment.

### Hadron

- **Context-mixing backend: Hadron meets its 20 %-under-zstd-22 target.** Each Hadron
  chunk also tries kzx CM (mem 22) over the raw chunk and keeps the smaller payload,
  stored under the backend tag (2) reserved since v0.1, so no new chunk format. Full
  22-file corpus: 27,934,141 -> 24,723,405 B (-20.34 % vs zstd -22); text/JSON/source
  17-22 % under zstd -22. Cost: ~663 s encode, and CM chunks decode at ~0.5 MB/s.
  kzx is pinned to =0.1.1; `golden.rs` pins its byte format.

### Fast mode

- **Fast defaults to chain depth 3 and `--level` now works in Fast.** L0..L9 map to
  depth 3/4/6/8/11/16/24/32/48/64. On a 5-file set (apache log, owid-co2 CSV, GitHub
  JSON, edgehtml.dll, GHCN) single-thread: 14,875,079 B / 4.95 s vs the old fixed
  depth 11 at 14,700,537 B / 6.73 s (-26 % time, +1.2 % size), level with zstd -12
  (14,884,826 B). `-m fast -l 4` reproduces the old output byte-for-byte.
- **Block literal coder, ~25 % faster, byte-identical.** `MixedLitModel3::encode_block`
  codes a whole literal run with the range-coder state in locals and `move_bits` as a
  const generic (a variable shift count was spilling the loop to the stack every
  bit). 76 -> 57 ns per literal on 11.2 M literals of edgehtml.dll
  (`examples/lit3_bench.rs`); in-situ `lit_mix3` 1006 -> 703 ms; Fast on the 5-file
  set 4.89 -> 4.46 s. Every mode that uses the 3-model coder gets the gain.
- **Speculative literal decode, ~10 % faster, same bytes.** Plain literals (93 % on
  edgehtml.dll) load and blend both child probabilities while the current bit
  decodes, so the per-bit serial chain is only the range step. 58-61 -> 51-54 ns per
  literal (`lit3_bench`, interleaved best-of-15); DLL decode 1023 -> 939 ms. No format
  change. Decode is still ~7x zstd: bitwise adaptive literals are latency-bound, and
  splitting them into parallel streams cannot help while contexts use the previous
  byte.

### Browser benchmark

- **Local browser UI vs Brotli 11.** `node browser/server.mjs` serves a drag-and-drop
  page that runs the local Implode CLI and Node's built-in Brotli 11 encoder on the
  same file, then reports compressed size, ratio, wall time, verification, and the
  winner. Includes built-in text/binary samples and runs only on `127.0.0.1`.
- **Photon web asset pipeline + browser decoder.** The browser lab scans a real
  website's HTML/CSS/JS/JSON/SVG assets, precompresses each with Photon, compares
  payloads to Brotli 11, and fetches Photon payloads that are decoded client-side
  through `implode_wasm.wasm`. `browser/build.ps1` produces the raw-WASM decoder.
  `/photon-demo.html` registers a module service worker that intercepts
  `/photon-site/` requests and returns decoded payloads as normal site responses;
  already-compressed images/fonts fall back to the normal route.
- **Small-web-asset and decoder work.** `implode compress --no-metadata` skips
  source TLVs so the compact container stays compact. Compact now accepts Photon
  single-chunk profiles and up to 1 MiB, dropping the fixed header/chunk table for
  web assets. The WASM decoder profile is stripped/debug-free/`opt-level=s`:
  **2.36 MB -> 594 KB**, with 38 KB CSS decode at ~0.92 ms in the Node probe.
  A 44-asset browser run measured 485.6 KB / 168 ms for Photon (93 fetch + 76
  decode) vs 448.8 KB / 107 ms for Brotli; the loss is still reported honestly.
- **Site pack + hybrid strategy.** Web assets are bundled into one `PHT1` pack
  (type-grouped, manifest-checked), with Photon, Brotli, CM, dictionary, and
  minified-Brotli pack candidates. The speed-first policy selects minified Brotli:
  **417.8 KB / 9 ms**, versus unminified Brotli **426.1 KB / 9-12 ms**. CM remains
  the size-first option at **414.1 KB** but needs ~2.1 s cold WASM decode. The
  service worker uses the winning pack, warms it during install, and caches
  decoded assets in `photon-site-assets-v4`. A shared 32 KiB site dictionary pack measured 470.9 KiB / 49 ms;
  smaller 1-16 KiB dictionaries were also measured and rejected because their total
  did not beat the pack.
- **Photon Web CM codec.** Added `photon-web`, a real context-mixing web pack
  codec built on `kzx` (order/history models, match model, logistic mixer, range
  coder). The 44-asset pack is **414.1 KiB**, beating the Brotli pack (**426.1
  KiB**) by about 10 KiB. The browser WASM decoder is 594 KiB and takes about
  **2.1 s cold** for the pack; decoded assets are cached by the service worker so
  repeat navigation is fast. This is a real size win with an explicit first-load
  speed trade.
- **Route-scoped packs + lazy prefetch.** The dependency graph of each HTML route
  is packed separately. `/index.html` is 4 assets / **12.5 KiB Brotli**; `/docs.html`
  is 4 assets / **24.3 KiB Brotli** or **21.8 KiB CM**. The service worker preloads
  the index route, serves lazy routes on navigation, and prefetches a route on link
  hover. Lazy CM routes also split into four independent blocks decoded by four Web\n  Workers; decoded assets are cached in `photon-site-assets-v4`. Images/fonts\n  remain native fallbacks.

### CLI and archive UX

- **Custom dictionaries are self-contained.** `dict-train` now uses a custom id
  (`100` by default, ids `0-4` reserved), and the dictionary payload is embedded
  in the `.vdx` via a `DICT_PAYLOAD` TLV. `verify` and `decompress` work without
  the original `.dict`; `--dict <file>` is still accepted for older archives.
  `implode info file.dict` now inspects a trained dictionary.
- **External dictionary payloads.** `implode compress --external-dict --dict file`
  keeps only the fingerprint in the container, for decoders that already own the
  dictionary (built-in web dictionaries or a separately cached site dictionary).
  Compression verification now supplies the encoder dictionary to the round-trip
  decoder, and the external-dictionary CLI round trip has a regression test.
- **Timestamps and original names survive ordinary compression.** Single-file
  archives record `SOURCE_MTIME`, `SOURCE_MODE`, and `SOURCE_NAME`; folder bundles
  store the same metadata in `IDXB3` entries. Restores put `.tar.gz`-style names
  back instead of shortening them, and `decompress -o -` writes a single file to
  stdout.
- **Bundles gained scriptable workflows.** `implode list bundle.vdx` prints entries;
  `implode extract bundle.vdx <path> [-o dir|-]` extracts selected files; all bundle
  extraction now rejects a file as the destination directory with a clear error.
- **RAR and 7z archives import as browseable bundles.** `implode sec old.rar` and
  `old.7z` use the installed WinRAR/7-Zip extractor, then pack the extracted tree as
  `IDXB3`. If the tool is unavailable, the error points at `--preserve-container`,
  which still round-trips the original archive exactly. `implode tools` reports 7-Zip.
- **Archive export is complete for preserved ZIPs.** `export-zip` accepts a
  preserved ZIP payload as well as a bundle and restores it byte-for-byte.
  ZIP comments, external attributes, timestamps, comments, extra fields, and empty
  directories round-trip through bundle import/export.
- **Clearer CLI failures and output.** `compress <directory>` points at `cmprs`;
  `compress -` defaults to `stdin.vdx`; unsupported stdout container writes are
  rejected explicitly. Duplicate error wrappers are suppressed, `--json` failures
  are machine-readable, and `open` refuses to hang without a terminal.
- **`--offset/--length` is limited to Photon Browse archives**, ordinary bundles
  are rejected, and `info` validates the body/chunk table instead of reporting a
  corrupt header as fact. `verify` reports bundle item counts rather than internal
  stream bytes. Compression summaries use the final container size and say
  "bytes larger" instead of negative savings.
- **`bench` accepts real corpus folders.** `--corpus <dir>` now accepts subdirectories,
  files directly inside the directory, or a single file, and tool discovery checks
  `%LOCALAPPDATA%\\Implode\\tools` like `implode tools`.
- **Maximum expansion ratio documentation corrected** to the real `1,000,000`
  default; `--max-speed`/`--fast-decode` help no longer promises a fixed size
  direction because both change the chunk plan.

### Performance

- **UTF-8 BOM no longer disables the line-transpose filter.** A BOM made the first
  physical line longer than the rest, so the one-chunk filter trial fell back to
  plain number padding while the chunked path could still select transpose. The
  filter now treats the BOM as head bytes. A 28,244,466-byte line log dropped from
  460,384 B to **11,041 B**; a 3 MB slice dropped from 84,844 B to **2,942 B**.
  Round-trip verified; T1 shows zero regressions. No wire-format change.

- **Single-chunk decode now uses the metadata/consume split.** A one-chunk file counted
  as "all CPUs" for the pipe gate, and the streaming decoder hardcoded the split off, so
  the CLI always took the inline loop. One chunk is now one decoder worker plus a
  metadata producer (when the output is ≥1 MiB): enwik8 decode 0.243 → 0.151 s (1.61×),
  owid-energy 0.271 → 0.219 s, apache 0.070 → 0.064 s. No wire or ratio change.

- **Windowed parallel DP.** The optimal parser now splits a chunk into the same
  64 KiB-aligned windows the greedy parser uses, runs one DP per window on the idle
  workers, and repairs window-local repeat offsets exactly as before. `-j1` output is
  byte-identical; `-jN` on a single chunk is no longer serial.
- **The final chunk encode keeps its workers.** The filter-trial helper (which must be
  serial and level-cheap) was also used for the final encode, silently forcing
  `threads: 0`. Trials and the final encode are now separate; this restores windowed
  parsing for every mode.
- **One chunk up to 32 MiB.** The default planner keeps inputs ≤ `ONE_CHUNK_MAX` in a
  single chunk and lets windowed parsing use the workers, instead of paying a chunk
  boundary and a second set of models. `--max-speed` / `IMPLODE_CHUNK_MIN_MB=0` keep
  the old chunks-for-throughput plan.
- **Cheaper effort at Balanced L4.** Filter selection runs at L0 (was accidentally
  running full DP trials), and the Q3 reparse is gated by a cheap Q2 model refit.
- **Balanced literal context 3 → 4 bits.** Every T1 file got smaller (−25,151 B total,
  −0.24 %) for 1-4 % encode; the field is per chunk, so no format bump.
- **Chunk v18: match-length context on the adaptive length/offset models.** Offset uses
  14 rows (previous offset × current match length class), length 2 rows (previous match
  length class). The encoder trials flat v17 and context v18 per chunk and writes
  whichever is smaller, so there is no default regression. T1 −9,960 B; whole-file
  owid-energy −5,472 B and apache −618 B; enwik8 stays flat and byte-identical.
- **Chunk v19: three-class context + small-chunk literal trials.** Flat/2-class/3-class
  are compared on the combined length+offset footprint (v17/v18/v19). Chunks ≤512 KiB
  trial literal context bits 4/6/8 and class/mix/mix3. T1 → **10,433,144 B** (−3,820
  from v18); notepad −2,114 B.
- **12 parse windows instead of 8.** T1 L4 → **10,432,767 B** and 46.3 s (from 51.9 s
  at 8 windows), on a 12-thread machine. Smaller machines keep `threads.min(12)`.
- **Experimental tANS/FSE literal backend (chunk v20, backend 5).** One 12-bit table per
  literal context, one decode lookup per symbol. Forced by `IMPLODE_LIT_FSE=1`; not the
  default. First numbers: enwik8 +3.6 % bytes for 1.20× decode; owid-energy +2.3 % for
  1.53×. Golden `v20fse_text256k.vdx` pins the decoder.
- **Block-adaptive FSE (chunk v21, backend 6) + trial.** Per-block 1/4/16 tables; best
  16-context block variant is still +4.0 % on enwik8 and slower to decode. A per-chunk
  trial (`IMPLODE_LIT_FSE_TRIAL`) never selects it. Logs gain ≤1.1× for +2.3-3.6 %, so
  no decode-optimized mode ships. v21 golden added.

Measured on T1 (14 files, `-m balanced -l 4 --dict none`): serial 10,471,797 B /
122.9 s → auto 10,472,075 B / **44.1 s** (+278 B). zstd -19 is 11,230,315 B / 38.7 s
and zstd -22 11,223,108 B / 57.6 s, so implode is **6.8 % smaller at 44.1 s** and
**6.7 % smaller and 25 % faster than -22**. Full tables in `BENCHMARKS.md`
(2026-10-27 entries).

## 0.4.0

### Added

- **A streaming API.** `compress_stream`, `compress_stream_seek`, `compress_stream_to_vec`
  and `decompress_stream` take a `Read` and a `Write` and keep at most `workers` chunks in
  flight, so memory is bounded by the thread count instead of the file size:
  **1 GB compress 1815 -> 505 MiB, 1 GB decode 1359 -> 141 MiB** peak RSS, decode flat from
  100 MB to 1 GB. `Control` carries a progress callback, an `Arc<AtomicBool>` cancel token,
  the thread limit, the body-buffer cap and the decode limits. Output is byte-identical to
  the buffer API except `-j1` above the mode target (re-tiled to stay bounded; documented in
  `docs/FORMAT.md` section 6). Cost: ~10-13 % wall time.
- **Cancellation inside the parsers**, every 16 KiB of greedy parse and once per DP block,
  so Max mode (up to 8 MiB per chunk at ~0.1 MB/s) stops promptly. New `Error::Cancelled`.
- **Decode limits**: `max_expansion_ratio` (default 1 000 000x) and `max_output_bytes`
  (default off), plus the structural `MAX_CHUNK_ORIGINAL` (64 MiB per chunk), all checked
  before allocation.
- **Identity-copy removal**: `Pipeline::preprocess` borrows (`Cow`) and `postprocess` takes
  the buffer, and decode writes into one output buffer sized from the chunk table.

### Changed

- **Mode names for users**: Balanced (default) and **Max** (the `neutron` encoder).
  `--mode fast` is now an alias for `balanced --level 0`; the Fast encoder is retired as an
  encode default and remains available to `implode bench --modes fast`. No wire change; the
  decoder still accepts every mode and version.
- `Error` is `#[non_exhaustive]`.
- The CLI streams both directions, writes `<out>.tmp` and renames on success, has
  `--progress`, cancels on Ctrl+C, and rejects trailing data after the declared body. Its
  decode path now verifies the container checksum by default.

### Fixed

- `Header::to_bytes` asserted the `u16` header length only in debug builds, so a release
  build could write a header no reader can parse (inputs above ~16 GiB Balanced). It is a
  hard `assert!` now, and `header_bytes` returns `Error::TooLarge` first.
- The passthrough compress report claimed `verified = false` exactly when verification was
  requested.

## 0.4.1

### Fixed

- **Windowed single-chunk parsing could silently corrupt the output.** An input that fits in
  one chunk (≤ 4 MiB Balanced) with more than one worker is parsed in windows, and every
  window starts from `Reps::new()` while the decoder keeps one global repeat-offset state;
  `repair_window_reps` rewrites the window-local repeats that would resolve differently. Two
  cases were missed: a repeat rewritten to an explicit match updated the *worker's* mirror
  state with `update(distance)` instead of the `move_to_front(k)` the worker actually did
  (differs for slot ≥ 2), and `Rep0`/`Rep0Short` before a window's first `New` were assumed to
  converge when slot 0 actually still held the previous window's distance. Either one leaves a
  later repeat pointing at the wrong distance: the archive decodes to the right length with
  the wrong bytes, and only the container checksum catches it. Reported by Voidex, whose
  archives are single-chunk at these sizes. Regression test:
  `windowed_repair_keeps_the_worker_local_state`.

## 0.3.0

### Changed

- **Parallel compression no longer over-splits: the chunk plan has a 4 MiB floor.**
  `-jN` used to mean "at least N chunks", so a file only a little over the 4 MiB parallel
  threshold was shattered into N: on the T1 corpus `-j8` cost **+5.996 %** bytes against
  `-j1`. It now plans no chunk smaller than **4 MiB**, clamped to the mode's own target size
  (Fast 2 MiB, Balanced 4 MiB, Neutron 4 MiB), which on the same corpus costs **+0.928 %**
  while keeping **1.63×** encode and **1.60×** decode speedup. Auto threading (`-j0`) is
  unchanged by construction — the floor can only cap an explicit `-jN`. Encoder-only; no
  wire change, existing files decode unchanged, decode stays parallel either way.
  Measurements and the full sweep: `BENCHMARKS.md`, 2026-10-18 (1).
- Version bumped from 0.2.0 to 0.3.0.

### Added

- **`--max-speed`**, which restores the old behaviour (`-jN` = "at least N chunks", no
  floor). `IMPLODE_CHUNK_MIN_MB` (MiB) still overrides the floor as before and is taken at
  face value; `IMPLODE_CHUNK_MIN_MB=0` disables it, which is what `--max-speed` does.
- **`IMPLODE_TRACE=1`** prints `comp_us=` / `dec_us=` / `chunks=` / `threads=` on stderr for
  `compress` and `decompress`, so a benchmark can separate process spawn and I/O from actual
  work. Dev-facing.
- **`docs/BENCH.md`** and a tiered harness: `scripts/bench.ps1 -Tier T0|T1|T2` (T0 smoke
  8.2 s from cold, 0.7 s warm; T1 dev a few minutes), a rival-result cache keyed by input
  hash + tool version, pinned corpus slices with sha256 manifests, and an incremental delta
  table. Dev-facing.

### Benchmarks — where Implode stands

Full method and tables in [`SCORECARD.md`](docs/notes/SCORECARD.md). Pinned corpus, single thread, no
dictionary, **equal compression time**, spawn-corrected, every cell round-trip SHA-verified.

- **Wins.** `owid-energy.csv` Fast and Balanced are the only points on the Pareto frontier.
  Decode speed beats both zstd and xz on 5 of 7 logs (and xz on 6 of 7).
- **Ties.** Scattered csv/json points within 1 % of zstd at equal time (`chinook.sql`
  Fast/Neutron, `owid-co2.csv` Fast), and `github-2012-01-01-0.json` / `enwik8` Balanced
  vs xz.
- **Loses.** Everywhere else. At equal time, vs zstd: logs **+23 %** (Fast) / **+14 %**
  (Balanced) / **+11 %** (Neutron); csv +3–6 %; json +1.6–9.3 %; fixed +2.7–13.2 %;
  exe +2.1–4.2 %; text +3.2–13.6 %. Vs xz, where its 64 MB window fits, logs Neutron
  **+38 %**. Decode is 1.5–8× slower than zstd on csv/exe/text.
- **Threads.** `-j8` buys 2.7–6× wall-clock; with the new 4 MiB floor its ratio cost on the
  T1 corpus is +0.93 % (from +6.00 %).
- **Fast is an encode-speed mode, plainly.** It decodes **8.9–64.6 % slower than Neutron on
  every file** and is bigger on every file, so it is dominated on size *and* decode — its
  only advantage is encode time. The static-literal variant that would fix that decode was
  measured (+0.32…+24.0 % bytes) and rejected; nothing in the decoder is tuned as if Fast
  were a decode mode.

### Measured and not shipped

Recorded in [`BENCHMARKS.md`](docs/notes/BENCHMARKS.md); no code in the tree.

- **Sharing entropy tables across chunks:** headers + tables are ~150 B/chunk (~0.6 % of a
  file), a file-wide table fits each chunk worse than its own, and it needs a chunk-version
  bump. Re-confirmed NO (2026-10-18 (1)(c)).
- **Static (rANS/Huffman) literals for Fast** (`IMPLODE_LIT_CODEC=static`): +0.32…+24.0 %
  bytes for −10…−78 % decode, where the byte cost is small the saving is too. Reverted.
- **Block-wise live-price first parse** (`B = 32 KiB` + one refit): −5.00 % on `linux.log`
  at ~equal time, but +1.28 % on `apache.log` and +0.42 % on `owid-energy.csv`, so it fails
  the "≤ default size on every file" gate. Its cause is understood (the live flow never
  considers the default's estimate-priced parse) and a fix is sketched but not built.
- **Adaptive-counter update rules:** count-based `1/(n+1.5)` (cap 31) is a uniform win but
  only 0.15–0.71 % (entirely the literal stream), below the 2 % bar, and would require a
  chunk-version bump. Two-rate averaging is worse everywhere; larger caps are much worse.
- **Balanced DP (`-l 4`):** 2–20 % smaller than Balanced greedy on every file but 3–167×
  slower, so at equal compression time it loses every win/tie the greedy path had.

## 0.2.0

First tagged release of the standalone engine.

### Changed

- **Neutron's default is one Q3 refit (two parses), not an unbounded adaptive sweep**
  (`0a22381`). The adaptive loop was previously enabled at every level, so Neutron's
  default wall-clock was unbounded (7 refits, ~80 s, on `linux.log` at L2) while
  equal-time tables quoted it as if it were fixed. The adaptive loop (cap 8 iterations,
  0.3 % bar) now runs only at the maximum-effort level `-l 9`.
  `IMPLODE_Q3_ITERS` / `IMPLODE_Q3_MIN_GAIN` still override. **Encoder-only; no wire
  change** — existing files decode unchanged.
- **The adaptive Q3 loop now needs two consecutive sub-threshold iterations to stop**
  (`Q3_PATIENCE = 2`), instead of aborting on the first one. A single iteration can dip
  below the bar on noise while the following ones still pay: on `linux.log` at `-l 9` this
  is 2.1 % smaller (155294 → 151992 bytes). Encoder-only; only affects `-l 9`.
- Version bumped from 0.1.0 to 0.2.0.

### Benchmarks — where Implode stands

Full method and tables in [`SCORECARD.md`](docs/notes/SCORECARD.md). Pinned corpus, single thread,
no dictionary, **equal compression time**, spawn-corrected, every cell round-trip
SHA-verified.

- **Wins.** `owid-energy.csv` Fast and Balanced are the only points on the Pareto frontier.
  Decode speed beats both zstd and xz on 5 of 7 logs (and xz on 6 of 7).
- **Ties.** Scattered csv/json points within 1 % of zstd at equal time (`chinook.sql`
  Fast/Neutron, `owid-co2.csv` Fast), and `github-2012-01-01-0.json` / `enwik8` Balanced
  vs xz.
- **Loses.** Everywhere else. At equal time, vs zstd: logs **+23 %** (Fast) / **+14 %**
  (Balanced) / **+11 %** (Neutron); csv +3–6 %; json +1.6–9.3 %; fixed +2.7–13.2 %;
  exe +2.1–4.2 %; text +3.2–13.6 %. Vs xz, where its 64 MB window fits, logs Neutron
  **+38 %**. Decode is 1.5–8× slower than zstd on csv/exe/text.
- **Threads.** `-j8` buys 2.7–6× wall-clock for a 1.25–18.3 % ratio loss — worst on
  single-chunk inputs, where the windowed parser engages.

### Measured and not shipped

Recorded in [`BENCHMARKS.md`](docs/notes/BENCHMARKS.md); no code in the tree.

- **Block-wise live-price first parse** (`B = 32 KiB` + one refit): −5.00 % on `linux.log`
  at ~equal time, but +1.28 % on `apache.log` and +0.42 % on `owid-energy.csv`, so it fails
  the "≤ default size on every file" gate. Its cause is understood (the live flow never
  considers the default's estimate-priced parse) and a fix is sketched but not built.
- **Adaptive-counter update rules:** count-based `1/(n+1.5)` (cap 31) is a uniform win but
  only 0.15–0.71 % (entirely the literal stream), below the 2 % bar, and would require a
  chunk-version bump. Two-rate averaging is worse everywhere; larger caps are much worse.
- **Balanced DP (`-l 4`):** 2–20 % smaller than Balanced greedy on every file but 3–167×
  slower, so at equal compression time it loses every win/tie the greedy path had.
