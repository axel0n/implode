# Changelog

Notable changes, newest first. The container format is defined by
`implode-core/src/format.rs` + `implode-core/src/pipeline/generic.rs` (chunk v1–v15).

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

Full method and tables in [`SCORECARD.md`](SCORECARD.md). Pinned corpus, single thread, no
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

Recorded in [`BENCHMARKS.md`](BENCHMARKS.md); no code in the tree.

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

Full method and tables in [`SCORECARD.md`](SCORECARD.md). Pinned corpus, single thread,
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

Recorded in [`BENCHMARKS.md`](BENCHMARKS.md); no code in the tree.

- **Block-wise live-price first parse** (`B = 32 KiB` + one refit): −5.00 % on `linux.log`
  at ~equal time, but +1.28 % on `apache.log` and +0.42 % on `owid-energy.csv`, so it fails
  the "≤ default size on every file" gate. Its cause is understood (the live flow never
  considers the default's estimate-priced parse) and a fix is sketched but not built.
- **Adaptive-counter update rules:** count-based `1/(n+1.5)` (cap 31) is a uniform win but
  only 0.15–0.71 % (entirely the literal stream), below the 2 % bar, and would require a
  chunk-version bump. Two-rate averaging is worse everywhere; larger caps are much worse.
- **Balanced DP (`-l 4`):** 2–20 % smaller than Balanced greedy on every file but 3–167×
  slower, so at equal compression time it loses every win/tie the greedy path had.
