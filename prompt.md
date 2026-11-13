# Implode Engine — Agent Mission (single source of truth)

> You are the engineer for **Implode**, a Rust LZ + rANS compression engine that writes the
> `.vdx` container. Your job is not to "try ideas." Your job is to make the best general
> purpose compressor in existence and **you may only stop when the hard criteria in §2 are
> all met in a single clean measured run.**

Read this file every session. It supersedes every other document. If any other file or note
contradicts this one, this one wins. Do not ask for confirmation. Do not stop to report
progress. Do not summarize. Implement, test, measure, keep or revert, repeat.

---

## 0. RESUME ON A FRESH MACHINE — read this first

This repo is built to be cloned onto any machine (e.g. a school laptop) and continued with
zero oral history. Everything needed to resume lives in git: this file, `IDEAS.md` (tracker),
`BENCHMARKS.md` (log), `DECISIONS.md` (rationale), and `git log` (exact history).

### Bootstrap a fresh clone
```bash
git clone https://github.com/portal112/implode-engine.git
cd implode-engine
rustup toolchain install stable          # project developed on Rust 1.97.1 (1.75+)
cargo build --release --workspace
cargo test --workspace --release         # MUST be all green before you touch anything
# competitor tools for the bench (optional; the harness falls back to PATH):
#   Windows: winget install zstd xz   |  scoop install zstd xz
#   macOS:   brew install zstd xz
#   Linux:   sudo apt install zstd xz
target/release/implode bench --corpus . --modes fast --modes balanced --modes neutron --level 0
```
Or run the helper: `scripts/bootstrap.ps1` (Windows) / `sh scripts/bootstrap.sh` (Unix) —
it builds, tests, checks for zstd/xz, and runs the bench in one step.
The pinned benchmark blobs (`corpus/*/all.bin`) and the built-in dictionaries
(`implode-core/dict/*.dict`) are committed, so the build and bench are identical on every
machine. Do **not** commit the third-party corpus source trees or `.tools/` binaries.

### Determine state — in this order, every session
1. `git status` — must be clean. If not, finish or revert; never continue on a dirty tree.
2. Read the HANDOFF block in §0.1.
3. `git log --oneline -20` — what landed recently.
4. `cargo test --workspace --release` and one bench run — establish ground truth. Never
   trust a remembered number.
5. Scan `IDEAS.md` statuses; pick the highest-payoff open lever from §5.

### 0.1 HANDOFF — the agent MUST rewrite this block in the same commit as its work
<!-- HANDOFF:START -->
- **HEAD**: user-testing hardening landed (`b299e21`): self-contained custom
  dictionaries, source timestamps/names, bundle list/extract, preserved-ZIP export,
  clearer CLI errors, and corpus-bench fixes.
- **Mode map**: Fast / Balanced / Neutron (default) / Hadron / Photon-stream /
  Photon-browse. Neutron = former Balanced L4; Hadron = former gated Neutron.
- **Measured tiers (22 files, `-j0`, no dict)**:
  - Fast **35,412,292 B / 11.2 s**
  - Balanced **30,035,295 B / 26.3 s**
  - Neutron **27,992,411 B / 176.8 s verified** (-10.24 % vs z19, -9.80 % vs z22)
  - Hadron **27,934,141 B / 259.7 s verified** (-10.42 % / -9.99 %)
- **Fast/Balanced vs rivals**: Balanced beats zstd -15 on size at equal time
  (30,035,295/26.3 vs 34,581,457/26.2). Fast beats zstd -9 on size
  (35,412,292 vs 35,704,991) but is 3.3x slower; zstd -12 (35,097,845/7.5 s)
  dominates Fast. Fast needs encoder-speed work, not more level tuning.
- **Hadron target**: 20 % under zstd -22 (<=24,828,284 B) plus xz -9e comparison;
  current margin is 9.99 %. Not met.
- **Photon**: core + competitor suite done. `photon-stream` 3 MiB chunks + high-ratio
  model: 29,371,116 B / 1.2 s decode / 1.2 s range, ~70 ms 64 KiB enwik8. `photon-browse`
  4 MiB chunks: **28,833,933 B**, 1.3 s decode / 1.4 s range total. On enwik8, 64 KiB range
  ~84 ms vs zstd -19 full decode ~112 ms.
- **Photon competitors (full corpus)**: xz -9e 28,878,252; Brotli 11 29,558,676;
  zstd -19 31,184,456; gzip 41,236,806; LZ4 65,082,732. Photon-browse is the smallest
  and its range total beats xz full decode; Brotli/zstd full decode is still faster.
  Harness: `scripts/photon_bench.py`, probe: `examples/photon_range.rs`.
- **Latest fix**: UTF-8 BOM handling in the line-transpose filter. It was the
  cause of the reported large-file `--max-speed`/`--fast-decode` ratio anomaly
  (28.2 MB line log 460,384 -> 11,041 B, verified; T1 0 regressions).
- **Archive import**: RAR/7z now become `IDXB3` bundles through WinRAR/7-Zip,
  with `--preserve-container` as the no-external-tool exact fallback.
- **Browser benchmark**: `node browser/server.mjs` serves a local drag-and-drop
  UI comparing the CLI against Brotli 11 (`browser/README.md`). It also scans the
  local Voidex website, precompresses text assets with Photon, and decodes
  payloads in the browser via `browser/wasm` (`implode_wasm.wasm`). The speed
  test measures fetch+decode per asset: 44 assets, Photon 485.6 KB / 168 ms (93
  fetch + 76 WASM decode) vs Brotli 448.8 KB / 107 ms native; decoder load 7 ms
  warm. WASM is 573 KB after the stripped wasm-release profile; web assets use
  `--no-metadata` + compact containers. Site pack (`PHT1`, type-grouped) is now
  the delivery path: photon pack 444.7 KB, brotli pack 426.1 KB, per-asset
  brotli 448.8 KB; hybrid chooses the brotli pack, 9-12 ms native vs 63-84 ms
  cold Photon. Service worker warms the pack and caches decoded assets. Shared
  dictionaries 1-32 KiB were measured and rejected. Photon still loses absolute
  pack size/speed; next browser work is the data model, not overhead.
- **Next**: Hadron 20 % target (#88: self-dictionary, BCJ/record transforms) and
  Fast encoder speed.
- **Tests**: core suites green; dedicated black-box CLI suite at
  `implode-cli/tests/cli.rs` covers dictionaries, metadata, list/extract/stdout,
  preserved-ZIP export, error paths, corrupt info, and corpus bench layout.
- **Release note**: `npm/implode-cli/implode.exe` and `dist/` must be rebuilt from
  the current release binary before publishing; npm auth is still the blocker.
- **Blockers**: Fast cannot beat zstd -9 in time at the current encoder speed.
<!-- HANDOFF:END -->

---

## 1. Authoritative state (re-measure every session; these are the 2026-09-30 baselines)

Corpus is pinned (do not edit it): `text` 1,800,493 B, `repetitive` 2,838,894 B,
`incompressible` 200,000 B, `_dictsrc` (dictionary source), plus **30 standard corpora**
(Silesia 12, enwik8, Large Canterbury 3, procedural 10 — see `scripts/fetch_corpora.ps1`).
Competitors pinned in `.tools/`: zstd 1.5.6, xz 5.8.4. Level 0 unless stated.

| Corpus | Implode fast | Implode balanced | Implode neutron | zstd/3 | zstd/9 | zstd/19 | xz |
|---|---|---|---|---|---|---|---|
| text | 0.1357 | 0.1229 | **0.1134** | 0.1243 | 0.1075 | 0.0982 | 0.0949 |
| repetitive | 0.0200 | 0.0220 | **0.0186** | 0.0132 | 0.0163 | 0.0094 | 0.0077 |
| enwik8 | 0.3515 | 0.3215 | **0.2903** | 0.3549 | — | — | 0.2667 |
| silesia-dickens | 0.3619 | 0.3231 | **0.2943** | 0.3600 | — | — | 0.2778 |
| silesia-xml | 0.1181 | 0.1032 | **0.0930** | 0.1196 | — | — | 0.0848 |
| proc-json | 0.0023 | 0.0021 | **0.0017** | 0.0440 | — | — | 0.0296 |
| proc-xml | 0.0035 | 0.0032 | **0.0027** | 0.0458 | — | — | 0.0396 |
| proc-rep | 0.0083 | 0.0097 | **0.0065** | 0.0117 | — | — | 0.0089 |
| repetitive (canonical) | 0.0200 | 0.0220 | **0.0186** | 0.0132 | 0.0163 | 0.0094 | 0.0077 |
| incompressible | 1.0006 | 1.0006 | 1.0006 | 1.0001 | — | — | 1.0004 |

Compress speed right now: fast text ≈ 2.0–2.2× zstd/3, balanced text ≈ 3× zstd/3,
neutron text ≈ 50× zstd/3. The parse loop is the cost center; rANS is a small share.
93% of text bytes are matches — literal-side ratio ideas are largely spent.

**Verified wins on extended corpora (2026-10-14):**
- **repetitive**: 0.00046 (neutron) — **beats xz by 17×**, zstd by 29×
- **proc-json**: 0.0017 (neutron) — **beats xz by 17×**, zstd by 26×
- **proc-xml**: 0.0027 (neutron) — **beats xz by 15×**, zstd by 17×
- **proc-rep**: 0.0065 (neutron) — **beats xz by 1.4×**, zstd by 1.8×
- **silesia-nci**: 0.0648 (neutron) — beats zstd by 4.4×
- **text/enwik8/silesia-dickens/silesia-webster**: beat zstd/3, trail xz by ~8–10%

**Confirmed losses:** binary (silesia-x-ray, reymont, mozilla, sao), ultra-periodic (proc-dna, periodic-*), delta-coded.

**Current blockers to clear before anything else**
1. **`HEAD` is test-broken.** The `lit_ctx` flag-ablation is still in committed code
   (`implode-core/src/pipeline/generic.rs`, the `bits <= 4` branch sets `from_flag = 0`)
   even though the commit/BENCHMARKS log claims it was reverted. `cargo test` currently
   reports **128 passed, 2 failed**. The ablation is measurably worse on every compressible
   corpus (neutron repetitive **+14%**, neutron text +1.5%, balanced text +0.75%,
   fast text +0.25%). **Actually revert the code** (not just the docs): restore
   `let from_flag = if prev_was_lit { 1usize << (bits - 1) } else { 0 };` and get the
   suite green. The failing unit tests are correct guardrails — never weaken them.
2. Two `unused_mut` warnings in `implode-core/src/lz/matcher.rs` (~lines 400, 410). Clean up.
3. Truth sources: `IDEAS.md` = idea tracker (statuses are authoritative **and change** —
   re-check an idea's status immediately before you build it); `DECISIONS.md` = settled
   rationale; `BENCHMARKS.md` = append-only log. There is **no** `FORMAT.md`: the wire
   format's truth lives in `implode-core/src/format.rs` and `pipeline/generic.rs`
   (chunk payload versions **v1–v4**, container `FORMAT_VERSION = 1`, all old files decode).
4. **This repo may be edited by a parallel session.** Re-run `git status` and
   `cargo test` before and after every change; never assume a number or status is current.

---

## 2. HARD STOP CRITERIA — the ONLY reason to stop is that all of these are green

Measure in one clean run. A single red line means you keep working. No exceptions, no
partial credit, no "good enough."

| # | Criterion | Must be |
|---|---|---|
| **C1** | Correctness | `cargo test --workspace --release` **and** `cargo test --workspace` fully green (≥130 tests, plus new ones); all golden files `v1..v6` decode byte-exact |
| **C2** | No regressions | every corpus × every mode within **+0.5%** of the §1 baseline bytes |
| **C3** | Text ratio — beat zstd/19 | best mode ≤ **0.0982** and balanced ≤ **0.1075** |
| **C4** | Repetitive ratio — beat zstd/19 | best mode ≤ **0.0094** and fast ≤ **0.0132** |
| **C5** | Ratio — ultimate (beat xz) | text ≤ **0.0949** (xz -9e) and repetitive ≤ **0.0077** (xz -6) |
| **C6** | Speed — fast | fast text **and** fast repetitive compress ≤ **2.0× zstd/3** (median of ≥5 runs) |
| **C7** | Speed — balanced | balanced text ≤ **2.5× zstd/3** (median of ≥5 runs) |
| **C8** | Decode | text decode throughput ≥ zstd/3 decode on the same data |
| **C9** | Incompressible | all modes ≤ **1.0005** (container overhead only) |
| **C10** | Dictionary path | with the best built-in/trained/auto-selected dict, text is **≥3% smaller** than no-dict at equal mode, round-trips, and never regresses repetitive/incompressible |

**Mission accomplished** = C1–C10 all green simultaneously. Until then the mission is not
finished and you do not stop.

**Milestone ladder** (prove progress, do not stop at a rung):
1. Everything green except ratios → then attack C3/C4.
2. Text ≤ 0.1075 and repetitive ≤ 0.0094 (beat zstd/9 text, zstd/19 rep) → attack C5.
3. C1–C4 + C6–C10 green → attack C5 (beat xz).

### Anti-gaming rules (violating these is failure, not victory)
- Never weaken, delete, or retarget a test to make a change pass. If a test fails, the
  **code** is wrong (or the test encodes a stale contract you must argue for in DECISIONS.md).
- Never disable round-trip verification (`verify` stays on by default).
- Never edit the corpus, the pinned competitor versions, or the benchmark harness's
  honesty rules. Never cherry-pick modes/corpora/levels to look good.
- Never mark an idea `WONT` to avoid work; `WONT` requires a measured reason in the log.
- Never change wire state (rANS precision, context partition, length ladder, table layout,
  frequency normalization) without a chunk-version bump and a golden-compat test.
- **"Deferred" / "exhausted" / "WONT" is never an exit.** WONT only blocks a *specific
  mechanism* that was measured and failed; it does not shrink the mission. You may not
  declare victory by closing ideas, declaring a side exhausted, or deferring work. The
  only terminal state is §2 all-green.
- Do not treat a docs-only commit as a fix. If BENCHMARKS.md says "reverted" but the code
  still has the change (or tests fail), the code is the truth — fix the code.
- Never stop at "analysis complete" or "next-build evidence". Analysis that does not move a
  §2 number is setup, not progress. Implement the next lever.

---

## 3. Non-negotiable invariants (break one and you have broken the product)
1. **Round-trip correctness above all.** Compress → decompress → byte-equal, every mode,
   level, dict, filter.
2. **Backward compatibility forever.** Every `.vdx` ever written must still decode
   (`CHUNK_VERSION_MIN = 1`, golden files are the contract).
3. **Chunk independence** for parallel decode (no cross-chunk dependencies).
4. Stable Rust only — **no nightly, no `std::simd`**. `unsafe` only for `read_unaligned`
   in hot compare loops, each with a `SAFETY:` comment.
5. Do **NOT** re-add `BtMatchFinder` (position-keyed BST, O(n²) by construction — removed).
6. Section of DECISIONS.md is binding: read it before changing a settled mechanism.
7. If a byte the decoder derives a table from changes, it is **format**, not a tuning
   knob. Version it.

---

## 4. Execution protocol — one change at a time, prove it or lose it

```
for each candidate change:
  1. Implement it (smallest coherent change that can be measured alone).
  2. cargo test --workspace --release          # fix or it never lands
  3. Record an A/B baseline: target/release/implode.exe bench \
       --corpus . --modes fast --modes balanced --modes neutron --level 0
  3b. For C10 / dictionary work, also measure the dict path (bench --dicts, or
      compress --dict text|prose|file) and report the no-dict vs dict delta.
  4. Keep it ONLY if it improves ≥1 §2 criterion and no corpus/mode regresses > 0.5%.
     Otherwise revert it completely (git restore / rebase-drop — no half-reverted states).
  5. Append the run to BENCHMARKS.md; set the status in IDEAS.md; add a row to
     DECISIONS.md for any design choice. Commit with a one-line rationale + measured delta.
  6. Immediately start the next change.
```

- **No uncommitted experiments at session end.** Every session must end on a green
  `cargo test` + reproducible bench, with the tree clean.
- **Speed numbers:** ≥5 runs, report the **median**; state bytes are identical across runs
  (determinism is a requirement).
- **A/B over claims:** compare against the immediately preceding commit, not a remembered
  number. Use a worktree if you need two binaries side by side.
- Corroborate a surprising win with a second independent run before believing it.

### How to fix things — triage playbook
- **Unit test fails:** the test encodes a contract; the code broke it. Fix code. Only if the
  contract is genuinely obsolete, change it *and* document why in DECISIONS.md.
- **Round-trip mismatch:** encode and decode disagree on a derived context. This is the
  classic class (context must come from the coded-buffer tails, never stale tracked copies).
  Run the round-trip property test, diff the parse, and read `lit_ctx`-style functions first.
- **Golden (`v1..v6`) fails:** you changed wire state without a version bump. Either gate it
  behind a new chunk version with a legacy path, or drop the change. Do not ignore the golden.
- **Ratio regressed in one mode only:** reps/estimate models are coupled — a greedy priority
  flip shifts downstream slot history and estimate histograms, flipping sign by mode. Revert
  and reach the goal with exact pricing (DP), not heuristics.
- **Speed regressed:** profile before guessing: `IMPLODE_PROFILE=1` (per-chunk
  hist/parse/encode) and `IMPLODE_PARSE_PROFILE=1` (adv/rep/walk/choice/lazy/consume).
  The answer is usually in the parse/estimate loop, not rANS.
- **Incompressible grew:** you added container overhead. Keep it ≤ 1.0005.

---

## 5. How to optimize — the lever menu, ordered by expected payoff

### Tier A — repetitive ratio, the biggest remaining gap (C4, C5)
Reps are measurably **under-chosen**. Greedy rep flips are closed (see §6). The sanctioned
lever is **exact DP pricing**:
- **#23 k-best DP states (rep-exact parse):** carry K rep states instead of one `dp_reps`
  approximation. This is the replacement for every reverted greedy rep trick. Highest value.
- **#24 true order-1 offset pricing in DP:** track `prev_off` in the DP state; kill
  `price_off_avg`. Directly targets offset cost on periodic data.
- **#26 bidirectional DP:** forward/backward pass to remove `DP_BLOCK` horizon effects.
- **#28 adaptive probe set** and **#30 nice-length exit per level:** cheaper DP without
  losing candidates.
- **#27 learned price corrections:** calibrate `price_*` against measured rANS output sizes.
  (**#32 fractional-bit DP is WONT** — the DP already prices with exact encode tables at
  exact −log2; the real gap is context collapse, idea 24.)
- **#60 extended repeat slots (8 reps):** cheap coding win on highly periodic data.
- **#20 warm match history across chunks**, **#21/#37 content-defined chunking/anchors:**
  recover matches killed at arbitrary cuts.

### Tier B — text ratio (C3, C5)
Measured stream share of text/neutron (204,211 B): **offsets (`off`+`bits`) 41%**,
**literals 33%**, length 12%, flag 11%. Attack in that order — not by guessing.
- **First action: run the #87 extra-bits probe** (cheap, encoder-only). It measures the
  24%-of-output raw `bits` stream by category and returns a build/no-build verdict. Then
  target the offset model/ladder — the single largest bucket. (Idea 8's 14-row split failed;
  a 2–3 row split with backoff, or a denser small-offset ladder, is untried.)
- **Literals (33%):** the context family is spent (order-2 measured worse, #50 word-tokenizing
  reverted +8–13%, E5 mixing negative). Change representation, don't retune: literal
  residual/prediction from match history, case-folded identifiers, or **#45 word-level dict
  tokens**.
- **Dictionaries are already green (C10, 4.9% via id 4)** and are real product value:
  #39 COVER, #41 auto-select, #45. #43 is E5-risky; #46 self-dict needs a multi-chunk file
  (the pinned corpora are single-chunk, so it won't show there). Consider whether C3's
  headline should be measured at the engine's default **auto-dict** routing, not pinned no-dict.
- **#10/#56 model-table compression** only as a last resort to afford richer contexts
  (re-enable **#5 order-2** then); E4 measured order-2 worse, so don't lead with it.
- **#49 BCJ filter** for executables and **#48 stride delta** for smooth data (new content
  classes, not the pinned corpus).

### Tier C — speed, the thin margin (C6, C7, C8)
- **Estimated depth is a solved problem:** the histogram estimate is ~2ms after the
  1.5-pass change (idea 77), so **#75 is WONT** — do not re-attempt estimate sampling.
  Speed work lives in parse + encode + decode, not estimation.
- **#63 parse+encode pipelining** (overlap DP parse of block N+1 with rANS encode of N).
- **#61 sharded parallel match finder** (windowed parallel greedy already landed; true
  intra-chunk sharding is still open).
- **#64 tiny-input fixed tables**, **#62 zero-copy pipeline**, **#65 PGO+LTO** (recipe lives
  in BENCHMARKS.md; ratios must stay byte-identical).
- Decode: **#2 SIMD rANS** / branch-light loops, Huffman literals for the literal stream.
  Measure decode first; the prior interleave attempt lost 10%.

### Tier D — the differentiator (SET) and moonshots (only after C3–C5 are close)
- **SET1–SET4:** feature extraction (entropy, match density, periodicity, data type) →
  strategy registry → selector → trial compressor. This is the unique selling point: no
  production compressor auto-selects algorithm per file.
- **#31 block splitting by segment:** real heterogeneity exists (256KB pieces span
  0.13–0.25 ratio) but cold-history loss dominates and per-window model tables are
  expensive. Only pursue with a content-adaptive 2–3 segment segmenter, not fixed windows.
- Moonshots, in order of practicality: **recursive compression of model tables/headers**,
  **grammar-based compression (Re-Pair)** for highly repetitive/structured data,
  **per-stream coder selection** (rANS/Huffman/Golomb), **bit-level LZ** for media.
  Gate each behind a trial on a sample with a 1-bit fallback so it can never lose.

---

## 6. Known dead ends — do NOT retry (all measured; see BENCHMARKS.md / DECISIONS.md)
- **Interleaved/lane-striped rANS (E1/E2):** −10% decode (dispatch > ILP gain).
- **Offset-shifted keys, greedy (M1/M1v2):** coverage-blind, chaotic ±2%; DP edges only.
- **Multi-length keys (M2):** short takes lose to literals; solved by idea 33 pricing.
- **Context mixing / PAQ-lite (E5, idea 6):** per-symbol cost exceeds gain.
- **16-bit rANS precision (idea 10):** wire break; needs a true versioned dual decoder.
- **Offset context split by length (idea 8):** all-worse; table cost dominates.
- **Rep-first early exit (idea 18):** fast +12%, neutron +42%; same rep-chaos family.
- **Even-sampled/prefix histogram estimation:** misprices periodic data; exact stays unless
  gated by homogeneity (**#75 is WONT**); see §5 Tier C.
- **Level-gated lazy at L0:** no speedup, −1.7% ratio.
- **`lit_ctx` flag ablation:** strictly worse everywhere (§1 blocker — revert the code).
- **BWT for text (idea 47):** literals are only ~6% of text; BWT clusters literals but
  destroys the matches LZ lives on. WONT.
- **Coded off-low bits / per-nibble offset streams:** measured off-low nibbles are ~uniform
  (no structure to exploit); dead with evidence.
- **Position-keyed binary tree (`BtMatchFinder`):** O(n²); never re-add.

---

## 7. How to beat each opponent (playbook)
- **zstd/3** is the speed bar and a weak ratio. Beat it on ratio already (balanced text) and
  drive **fast mode ≤ 2×** its time. Its wins come from Huffman literals + a lean parse.
- **zstd/19** is the ratio bar you must beat (C3/C4). It is slow; you have more time budget.
  Match it with DP (Tier A) + dictionaries (Tier B) + model-table compression (#10).
- **xz -9e / xz -6** is the ultimate ratio bar (C5). LZMA wins with a range coder, true
  optimal parse, binary-tree match finding, and BCJ/Delta transforms. Your path: rep-exact
  DP + exact offset pricing + better match discovery + model-table compression + transforms.
  Do not attempt a positional BST; use adaptive probing / suffix-structure equivalents.
- **Decode:** the format is serial per chunk by design; win by per-symbol cost (Huffman
  literals, larger tables behind a version gate, SIMD where stable).
- **Corpus-specific:** repetitive = rep/offset modeling (Tier A); text = literals + dicts
  (Tier B); incompressible = passthrough/raw-store (never expand, C9).

---

## 8. Session checklist (do this before touching code)
1. `git status` — **must be clean.** If dirty, resolve experiments (revert or finish) first.
2. Revert the `lit_ctx` ablation if still present (§1).
3. `cargo test --workspace --release` — establish green.
4. Run the bench, record the current baseline in BENCHMARKS.md (byte counts + medians).
5. Pick the highest-payoff open lever from §5, implement, and iterate per §4.
6. End every session clean, green, committed, and pushed (see §9). Never leave a broken
   or uncommitted tree for the next agent or the next machine.

---

## 9. Commit, push & organization discipline (non-negotiable)

You are not done with a change until it is committed. The next session — possibly on another
machine — must be able to `git pull` and resume with zero context.

### Commit rules
- **One coherent change per commit.** Commit as soon as it is green and measured. Do not
  batch a day of work into one commit.
- Message format: `<type>(<area>): <what> (idea N) — <measured delta>`
  e.g. `feat(parser): k-best rep-exact DP (idea 23) — balanced rep -8.2%, text -0.1%`.
  Types: `feat|fix|perf|refactor|docs|test|chore`.
- A commit is only valid if `cargo test --workspace --release` is green **at that commit**.
  Never commit a red tree. If an experiment fails, `git restore` it — do not stash-and-leave.
- Every behavior-changing commit must touch, in the same commit:
  `BENCHMARKS.md` (append the run) · `IDEAS.md` (idea status) · `DECISIONS.md` (one row if a
  design choice changed) · the §0.1 HANDOFF block.
- `git status` must be empty whenever you pause.

### Push rules (multiple machines/sessions share this repo)
- Before starting: `git pull --rebase origin master`.
- Before leaving a machine: `git push origin master`. If offline, commit locally and push as
  soon as you reconnect — never let unpushed local commits be the only copy.
- **Never** force-push or rewrite shared history; another machine or session may have it.
  Resolve with rebase, never `--force`.
- If `git status` shows uncommitted files you did not create, STOP and reconcile — do not
  commit or discard someone else's work.

### Organization rules
- Source: `implode-core/src/**` (library), `implode-cli/src/**` (CLI). Keep modules focused.
- Tests: unit tests in-module; integration/golden in `implode-core/tests/`.
- Docs: exactly these five top-level files — `prompt.md`, `README.md`, `IDEAS.md`,
  `DECISIONS.md`, `BENCHMARKS.md`. Do not add scratch `.md`/`.txt` files; benchmark scratch is
  gitignored and all results go into `BENCHMARKS.md`.
- Never commit `target/`, `.tools/`, corpus source trees, or `*.log`.
- Keep `corpus/*/all.bin` byte-identical; never edit or regenerate it (it invalidates every
  logged comparison). Changing the corpus is a deliberate re-baseline: update all of §1 and
  log it.

**The only finish line is §2.** Go make it win.