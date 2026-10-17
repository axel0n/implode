# Changelog

Notable changes, newest first. The container format is defined by
`implode-core/src/format.rs` + `implode-core/src/pipeline/generic.rs` (chunk v1–v15).

## Unreleased

### Added

- **`IMPLODE_CHUNK_MIN_MB` — an opt-in floor on parallel chunk size.** Off by default, so
  behaviour is unchanged unless you set it. `-jN` means "at least N chunks", which shatters a
  file that is only a little over the 4 MiB parallel threshold: `linux.log` (4.5 MiB) at
  `-j8` becomes 8 chunks and costs **+18.27 %** bytes, `dictsrctext.bin` (6.0 MiB) **+40.25 %**.
  Setting `IMPLODE_CHUNK_MIN_MB=4` caps the chunk count at `ceil(total / 4 MiB)`, cutting
  those to **+3.33 %** (2 chunks) and **+2.39 %** (2 chunks) respectively. It is a
  parallelism-vs-ratio trade, not a free win — fewer chunks means less speedup — which is why
  the default is left alone. Encoder-only; no wire change, and decode is parallel either way.
  Measurements: `BENCHMARKS.md`, 2026-10-17 (4).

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
