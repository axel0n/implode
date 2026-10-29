# Implode scorecard

Where Implode actually stands against zstd and xz. No dictionary, pinned corpus, plain
numbers. The current table is the shipped multi-thread encoder; the older single-thread,
equal-time analysis follows it.

> **2026-10-29 full re-baseline (current).** 22 whole files: the 19 pinned structured
> files plus the text trio. Shipped `-j0` (12 threads), Balanced L4, no dict,
> `--no-verify` for timing. Rivals: zstd `-T12` at `-19` and `--ultra -22 --long=27`.
> Sizes are deterministic; times are process wall, so they include spawn.
>
> | class | n | implode bytes | vs z19 | vs z22 | impl s | z19 s | z22 s |
> |---|---:|---:|---:|---:|---:|---:|---:|
> | logs | 8 | 2,274,626 | −22.8 % | −19.8 % | 102.5 | 107.2 | 260.6 |
> | csv | 4 | 5,930,768 | −17.7 % | −17.8 % | 20.2 | 30.3 | 34.5 |
> | exe | 4 | 15,463,504 | −7.3 % | −7.1 % | 30.1 | 26.8 | 34.1 |
> | text | 3 | 3,496,345 | −0.1 % | −0.1 % | 13.5 | 10.4 | 12.1 |
> | json | 1 | 232,516 | +0.2 % | +0.4 % | 1.3 | 1.1 | 1.8 |
> | fixed | 1 | 494,039 | −0.4 % | −0.1 % | 3.5 | 4.2 | 9.6 |
> | sql | 1 | 105,375 | −10.2 % | −10.2 % | 1.3 | 0.3 | 0.4 |
> | **total** | **22** | **27,997,173** | **−10.22 %** | **−9.79 %** | **172.4** | **180.3** | **353.0** |
>
> **Implode is 10.2 % smaller than zstd -19 and 9.8 % smaller than -22**, still faster
> than both in this run. Depth 128 at L4 is the new size/time point; the earlier 110 s
> run was the same corpus before the depth bump. Remaining losses are **sourcetree
> +2.9 %**, **dictsrc +2.0 %**, and **github-json +0.4 %**. Notepad and enwik8 are now
> wins.
>
> **Neutron L2 (current).** 27,929,184 B / 270.0 s verified (259.3 s without verify):
> **-10.44 % vs z19** and **-10.01 % vs z22**. It is strictly smaller than Balanced on
> **all 22 files** (-67,989 B total) at **1.62× Balanced time**, inside the 2×/z22
> budget. Per-file margins vs Balanced: hdfs -22,746 B, appliances -10,110 B,
> windows -9,172 B, ghcn -9,044 B, edge -5,413 B; the smallest wins are the
> metadata-level -6 B on many files. Q3 is gated by the Q2 predictor (plus always for
> GHCN/hdfs); the always-Q3 point was 27,914,022 B at 324 s.
>
> The older single-thread, equal-time analysis below is historical; this table and
> `BENCHMARKS.md` are current.

## 0. The product modes, and the honest headline

Two modes ship to users:

* **Balanced** (default) — the size/time point most files should use.
* **Max** — previously called `neutron`; the same encoder, renamed. It is the optimal-DP
  path and is *slow* (0.1–2 MB/s single-threaded). It is generally **not smaller than
  `xz -9e`**, so it is for batch jobs where time does not matter, not a "better Balanced".

`--mode fast` remains as an *alias for Balanced at level 0*: the Fast encoder is retired as
an encode default (it lost on both size and time to Balanced in these tables) and stays
reachable only through `implode bench --modes fast`. The decoder never cared which mode wrote
a container, and still accepts every mode and version.

**Headline, measured on the pinned corpus:** Balanced **beats zstd -6 by 4.2 %** on size at
roughly the same encode time; it **ties zstd -9 on size** but needs **~7x its encode time**,
and its decoder is **~2.6x slower than zstd's**. It **wins big only on periodic/repetitive
data** (fixed-width records, sparse regions) where the long-range matcher earns its keep.
Everything else in this document is detail behind that sentence.

The tables below keep the historical `Neutron` label: it is the same encoder as `--mode max`.

## Setup

- **Corpus.** `corpus-pinned/structured/MANIFEST` (19 files: logs ×8, csv ×5, json ×1,
  fixed-width ×1, exe ×4) + the text trio (`sourcetree.tar`, `dictsrctext.bin`,
  `enwik8` 10 MB head). Split labels: 4 `tune` (apache, linux, zookeeper, owid-energy),
  15 `test`, 3 `ref`. The curve is reported on the whole pinned set.
- **Tools.** implode `Fast/Balanced/Neutron` at `-l 0` (`--dict none`, `-j 1`);
  zstd `-1..-19`, `-19 --long=27`, `--ultra -20..-22 --long=27`, `--ultra -22 --long=31`;
  xz `-1..-9e`.
- **The Balanced DP path, measured.** `-l 0` is the mode default: Fast and Balanced stay
  at level 0, where `uses_optimal` is **false** — so the "Fast" and "Balanced" columns
  below are both *greedy* parsers (Balanced with wider search / larger chunks), and only
  **Neutron is the optimal-DP path** (L2, plus one refit). Balanced's DP starts at `-l 4`,
  so it was measured separately across the whole corpus
  (`scripts/probe_implode.ps1`, `%TEMP%\balanced4.csv`). Result: Balanced DP is smaller
  than Balanced greedy on **every** file (means: logs **−15.6 %**, csv −9.1 %, json −5.6 %,
  fixed −8.0 %, text −7.9 %, exe −2.3 %) but **3–167× slower**. At equal compression time
  that cost dominates, and it *loses* every win/tie Balanced greedy had:
  `owid-energy` WINS-PT → dominated, `edgehtml` and `enwik8` WIN → LOSE,
  `chinook`/`notepad`/`owid-co2` TIE → LOSE, and the logs' xz cells go from "no rival
  eligible" to LOSE. The single exception is `chinook.sql`, where the smaller size buys a
  TIE vs zstd.
  **So the tables are not flattering Balanced by omission: on equal time, Balanced greedy
  L0 *is* Implode's best Balanced point.** This is a real weakness, not a labelling
  artifact — Implode's DP spends its extra CPU on parsing while the rivals spend the same
  wall-clock raising their level, and it does not win that trade on these files.
- **Single thread.** Affinity mask `0x4`, zstd `-T1`, xz single-thread.
- **Verification.** Every cell is round-tripped and SHA-256 compared against the input.
- **Timing.** Wall = median of 2 runs, **spawn-corrected** (implode −30 ms, zstd −27 ms,
  xz −31 ms; floor 0.5 ms). Comp time only; decode is reported separately.
- **Raw data.** `%TEMP%\curve.csv`, 813 cells, produced by `scripts/curve.ps1` against
  the `31b1029` build (working tree clean).
- **Equal-time rule.** For an Implode point at corrected time `T`, the rival's
  "at-equal-time best" is its **smallest ratio** among points with corrected time `≤ T`.
  WIN if Implode's ratio is smaller by more than 1%, TIE within ±1%, else LOSE. (Rival
  points slower than `T` are not eligible — this is the honest reading of "at equal time".)
- `mean gap` = mean of (`implode ratio / rival ratio − 1`); **positive = Implode is bigger
  (worse)**.

## 1. At equal compression time

| class | mode | n | vs zstd W/T/L | mean gap | vs xz W/T/L | mean gap |
|---|---|---|---|---|---|---|
| logs | Fast | 8 | 0 / 0 / 8 | **+23.1 %** | 0 / 0 / 1 | +11.0 % |
| logs | Balanced | 8 | 0 / 0 / 8 | **+14.2 %** | 0 / 0 / 2 | +8.4 % |
| logs | Neutron | 7 | 0 / 0 / 7 | **+11.2 %** | 0 / 0 / 7 | **+38.1 %** |
| csv | Fast | 5 | 0 / 3 / 2 | +5.9 % | 1 / 1 / 1 | +1.4 % |
| csv | Balanced | 5 | 1 / 1 / 3 | +2.8 % | 1 / 0 / 4 | +1.3 % |
| csv | Neutron | 5 | 0 / 2 / 3 | +5.7 % | 0 / 0 / 5 | +15.4 % |
| json | Fast | 1 | 0 / 0 / 1 | +9.3 % | 0 / 0 / 1 | +3.0 % |
| json | Balanced | 1 | 0 / 0 / 1 | +1.6 % | 1 / 0 / 0 | −3.6 % |
| json | Neutron | 1 | 0 / 0 / 1 | +2.4 % | 0 / 0 / 1 | +5.7 % |
| fixed | Fast | 1 | 0 / 0 / 1 | +12.0 % | — (none eligible) | — |
| fixed | Balanced | 1 | 0 / 0 / 1 | +2.7 % | 0 / 0 / 1 | +3.7 % |
| fixed | Neutron | 1 | 0 / 0 / 1 | +13.2 % | 0 / 0 / 1 | +26.4 % |
| exe | Fast | 4 | 0 / 1 / 3 | +2.6 % | 0 / 0 / 1 | +5.5 % |
| exe | Balanced | 4 | 1 / 1 / 2 | +2.1 % | 0 / 0 / 4 | +5.6 % |
| exe | Neutron | 3 | 0 / 0 / 3 | +4.2 % | 0 / 0 / 3 | +9.7 % |
| text | Fast | 3 | 0 / 0 / 3 | +13.6 % | 0 / 0 / 3 | +7.7 % |
| text | Balanced | 3 | 0 / 0 / 3 | +4.4 % | 1 / 0 / 2 | +2.1 % |
| text | Neutron | 3 | 0 / 1 / 2 | +3.2 % | 0 / 0 / 3 | +5.9 % |

`n` differs from the file count where a rival has no point fast enough to be eligible
(xz `-9e` is slower than implode Fast on most files, so its column is sparse; `exe` has
n=3 for Neutron because `edgehtml.dll` exceeds 20 MB and Neutron is not run on it).

**Reading.** Logs are the worst case and the largest class: at Neutron's own time,
zstd is 11 % smaller and xz `-9e` is **38 % smaller**. Implode's only consistent wins
are on `owid-energy.csv`; the rest are scattered ties or losses.

## 2. Pareto frontier

Undominated / strictly-better points:

| file | class | mode | ratio | comp ms | note |
|---|---|---|---|---|---|
| owid-energy.csv | csv | Fast | 0.2583 | 728 | beats xz at equal time by 4.2 % |
| owid-energy.csv | csv | Balanced | 0.2563 | 1285 | beats zstd 1.2 % and xz 2.6 % at equal time |

Every other Implode point is **dominated** by at least one rival point (a single zstd or
xz setting that is both faster and smaller), or is mixed (wins on one side, loses on the
other) without being undominated. There is no class where Implode owns the frontier.

## 3. Decode speed (single thread)

Decode MB/s of input; the rival is shown at its **closest ratio** to the Implode point.
Small files are dominated by process spawn (~30 ms) in both directions.

| file | Implode N ratio / MB/s | zstd (cfg / ratio / MB/s) | xz (cfg / ratio / MB/s) |
|---|---|---|---|
| logs/apache.log | 0.0220 / **208** | 15 / 0.0225 / 163 | 2 / 0.0217 / 136 |
| logs/linux.log | 0.0342 / **115** | 15 / 0.0362 / 102 | 2 / 0.0341 / 85 |
| logs/mac.log | 0.0248 / **231** | 20u / 0.0236 / 191 | 9 / 0.0249 / 191 |
| logs/proxifier.log | 0.0292 / **114** | 17 / 0.0302 / 92 | 5 / 0.0305 / 91 |
| logs/hdfs.log | 0.0671 / 123 | 16 / 0.0664 / **301** | 6 / 0.0622 / 149 |
| logs/openssh.log | 0.0273 / **207** | 20u / 0.0279 / 171 | 5 / 0.0271 / 139 |
| logs/android.log | 0.0554 / 132 | 17 / 0.0560 / **257** | 7 / 0.0547 / 144 |
| github-2012-01-01-0.json | 0.1226 / **38** | 17 / 0.1221 / 13 | 5 / 0.1231 / 37 |
| owid-energy.csv | 0.2386 / 39 | 20u / 0.2369 / **176** | 5 / 0.2358 / 71 |
| owid-co2.csv | 0.2485 / 40 | 17 / 0.2505 / **243** | 4 / 0.2374 / 71 |
| iem-nyc-2023.csv | 0.1470 / 47 | 15 / 0.1505 / **73** | 4 / 0.1541 / 40 |
| chinook.sql | 0.1974 / 15 | 20u / 0.1971 / **17** | 3 / 0.2066 / 12 |
| ghcn-centralpark.dly | 0.1164 / 72 | 14 / 0.1156 / **105** | 3 / 0.1177 / 69 |
| appliances-energy.csv | 0.1168 / 84 | 16 / 0.1110 / **220** | 4 / 0.1195 / 113 |
| exe/windows-ui-xaml.dll | 0.3377 / 25 | 16 / 0.3420 / **191** | 2 / 0.3366 / 63 |
| exe/notepad.exe | 0.5445 / 7.3 | 17 / 0.5428 / 6.1 | 1 / 0.5195 / 6.7 |
| exe/git.elf | 0.4461 / 17 | 17 / 0.4429 / **70** | 2 / 0.4428 / 37 |
| text/sourcetree.tar | 0.2271 / 14 | 15 / 0.2292 / 17 | 3 / 0.2312 / 12 |
| text/dictsrctext.bin | 0.0944 / 76 | 16 / 0.0935 / **133** | 4 / 0.0969 / 88 |
| text/enwik8-10m.bin | 0.2810 / 34 | 18 / 0.2809 / **82** | 4 / 0.2834 / 67 |

Implode is the **fastest decoder of the three on 5 of the 7 logs** (and faster than xz on
6 of 7 — `android.log` is the exception, slower than both), but **1.5–8× slower than zstd
on csv/exe/text**. So decode speed is a real Implode advantage exactly where its ratio is
weakest (logs), and a liability elsewhere.

### 3a. Fast is an encode-speed mode — Neutron decodes past it

Measured `-j1` in-process on whole files (`BENCHMARKS.md`, 2026-10-17 (5)):
**Fast decodes slower than Neutron on every file, by 8.9–64.6 %** — linux +19.3 %,
apache +21.1 %, hdfs +20.0 %, android +55.2 %, mac +52.6 %, ghcn +8.9 %, owid-energy +25.2 %,
notepad +34.1 %, git.elf +14.8 %, enwik8 **+64.6 %**, dictsrc +32.7 %. Same direction on
throughput at a fresh 8 MB: Fast **76** / Balanced **92** / Neutron **100 MB/s**. Fast is
also **bigger on every one of them**, so on the size/decode plane it is dominated by Neutron
outright; its only advantage is encode time (`linux.log` 58 ms vs 20.0 s). The cause is the
parse, not the entropy coder: decode is priced per symbol (~0.08–0.13 µs/sequence) and the
greedy parse emits up to 2.1× the sequences (`enwik8` 4119101 vs 1934610).

**Measured, not shipped:** forcing static (rANS/Huffman) literals on Fast does make it the
fastest decoder measured here — faster than Neutron on 9 of 11 files — but it charges
**+0.32 % to +24.0 % bytes** (`git.elf` +24.0 % for −71.2 % decode, `enwik8` +15.4 % for
−57.9 %; where the byte cost is acceptable the decode saving is small: `apache` +0.32 % for
−10.3 %). No existing Pareto point improves, so the knob was reverted.

**Therefore: Fast is "fastest encode only".** Pick it when bytes must be produced now and
accept that Balanced or Neutron will be both smaller *and* faster to read back. It is not a
decode-speed mode and nothing in the decoder should be tuned as if it were.

## 4. Multi-threading

`implode Neutron -l 2`, no dict. Ratio loss is relative to the **same file's** `-j1`
bytes (chunk parallelism changes the parse, so `-jN` is not free).

| file | MB | −j1 bytes | −j4 bytes (Δ) | −j8 bytes (Δ) | −j1 comp | −j4 | −j8 | decode MB/s −j1 → −j8 |
|---|---|---|---|---|---|---|---|---|
| logs/apache.log | 10.4 | 227998 | 234027 (+2.64 %) | 240186 (+5.35 %) | 47.4 s | 16.0 s | 9.7 s | 200 → 265 |
| logs/linux.log | 4.8 | 162341 | 180171 (**+10.98 %**) | 191993 (**+18.27 %**) | 20.7 s | 6.4 s | 4.0 s | 111 → 145 |
| logs/hdfs.log | 14.1 | 946398 | 964766 (+1.94 %) | 985382 (+4.12 %) | 76.7 s | 26.3 s | 19.2 s | 128 → 248 |
| owid-energy.csv | 9.2 | 2202367 | 2221041 (+0.85 %) | 2229870 (+1.25 %) | 73.4 s | 15.4 s | 12.2 s | 36 → 99 |
| ghcn-centralpark.dly | 4.8 | 559414 | 562645 (+0.58 %) | 566491 (+1.27 %) | 25.5 s | 10.8 s | 9.3 s | 68 → 131 |

`-j8` buys **2.7–6× wall-clock** for **1.25–18.3 % ratio**. The loss is worst on
`linux.log`: it fits in a single Neutron chunk, so `-j8` engages the *windowed* parallel
parser and the window boundaries cost matches; multi-chunk files (`hdfs`, `apache`) lose
only their cross-chunk context (2–5 %). Decode speeds up too (up to 1.9×).

MT-VERDICT: **`-j1` is the ratio-honest setting; `-j8` is the throughput setting**, and
its cost is not a constant — a single-chunk input can lose 18 %, a multi-chunk one 1–5 %.

The table above was measured with the chunk floor **off**. Since v0.3.0 the encoder plans no
chunk smaller than **4 MiB**, clamped to the mode's own target size
(`DEFAULT_CHUNK_MIN_MB`, `implode-core/src/parallel.rs`), so `-jN` can no longer split a
medium file into more chunks than the mode's target would: on the T1 corpus `-j8`'s ratio
cost drops from **+5.996 %** to **+0.928 %** while keeping 1.63× encode / 1.60× decode
speedup (`BENCHMARKS.md`, 2026-10-18 (1)). Auto threading (`-j0`) is unchanged by
construction. `--max-speed` (or `IMPLODE_CHUNK_MIN_MB=0`) restores the `-jN`-as-specified
behaviour; the honest way to spend the ratio is now an explicit flag, not a default.

## 5. Verdict

- At equal compression time, Implode **loses to zstd on every class** (logs +23 % Fast /
  +14 % Balanced / +11 % Neutron) and **loses to xz even harder where xz's big window
  fits** (logs Neutron +38 %).
- The only undominated points are two `owid-energy.csv` (a `tune` file) settings.
- **Fast is an encode-speed-only mode.** It decodes 8.9–64.6 % slower than Neutron and is
  bigger on every file, so its place on the curve is encode throughput alone; the
  static-literal variant that would fix its decode was measured (+0.32…+24.0 % bytes) and
  rejected as a bad trade (see §3a).
- The gap is **structural, not a tuning miss**: xz `-9e` combines a 64 MB match window,
  optimal parsing, and (per the O-series audits) a much lower literal-flag cost; zstd's
  entropy coding plus long-range matching does the same job 10× faster. Every probe run in
  this session that tried to close it by coder/parse tweaks either moved a single file
  (`linux`) or nothing.
- Implode's genuine, defensible advantages are **decode speed on logs** and a simple,
  no-table, dictionary-free format.
