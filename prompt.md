# Implode Engine — Agent Prompt

## Goal

Beat competitors (zstd, xz) by producing **smaller files in less time**.

## Execution Protocol

**Do NOT stop after each idea.** Work through ALL improvements in a single continuous session. For each idea:
1. Implement it
2. Run `cargo test --workspace --release` — if it fails, fix it
3. Run `cargo test --release -p implode-core --lib bench` — if it doesn't help, revert it
4. **Immediately move to the next idea**

Do not ask for confirmation. Do not summarize what you did. Do not stop to report progress. Keep going until every idea in this file is either implemented with passing tests, or explicitly marked as WONT with a reason.

---

## Performance Gaps (2026-09-26, Ryzen 7950X)

| Metric | Implode Best | Competitor Best | Gap |
|--------|-------------|-----------------|-----|
| Text ratio | 0.1246 (Balanced) | 0.0949 (xz/-9e) | **+31% worse** |
| Repetitive ratio | 0.0291 (Neutron) | 0.0077 (xz/-6) | **3.8x worse** |
| Speed (text) | 129 ms | 15 ms (zstd/3) | **8.6x slower** |
| Speed (repetitive) | 57 ms | 12 ms (zstd/3) | **4.8x slower** |

### Root Causes
1. **Entropy coder is slow**: byte-at-a-time rANS, no SIMD, no interleaving
2. **Match finder is approximate**: hash chains miss matches that exact methods find
3. **No transforms**: no BWT, no BCJ, no RLE — one algorithm for everything
4. **Parser is shallow**: lazy 1-ahead, no true optimal parsing on repetitive data

---

## Design Constraints (Do NOT Violate)

These are settled decisions. Read `DECISIONS.md` for full rationale.

### Format & Container
- Magic `VDX1`, version u8, little-endian fixed header, big-endian TLV
- xxHash64 for checksum (not CRC32, not SHA-256)
- Independent chunks (not linked blocks) — enables parallel decode
- 5 separate rANS streams: Flag, Literal, Length, Offset, Offset-Low
- rANS reversed encoding: `x = (x/f)*L + (x%f) + c`
- `SCALE_BITS = 12`, `L = 4096`, `STATE_LO = 1<<23`, `RENORM_SHIFT = 19`
- `UNIFORM_PRIOR = 1` added to every histogram (panic-free encode)
- `MAX_MATCH_LEN = 273`, `OFF_ALPHABET = 224`, `OFF_CTX = 6` (7 rows)
- TLV lengths as u32 varint, chunk entry = 16B (u64/u32/u32)

### LZ Matching
- Hash-chain matcher (NOT suffix array, NOT binary tree)
- **`BtMatchFinder` was REMOVED** — degenerate BST by construction, O(n²) on repetitive. Do NOT re-add it.
- Fast = Greedy, Balanced = Lazy (1-ahead), Neutron = Optimal DP
- `lazy_ahead = 1` (2 at level≥6), `lazy_min_gain = 1` (2 at level≥3)
- Depth = 1+level (Fast), 8+3×level (Balanced), 32+12×level (Neutron)
- Match window: 1MiB (Fast), 8MiB (Balanced), 64MiB (Neutron)
- `DP_BLOCK = 1MiB`, `probe_lengths`: 3..8, max, max-1, powers of 2
- 4 repeat offsets + `REP0_SHORT`
- Multi-salt hash tables (`MultiHashMatchFinder`) — does NOT match differing bytes; offset-shifted keys are the follow-up
- **Balanced optimal DP gated at level ≥ 4** — text +7.6%, periodic −7.6%. Default level 0 unchanged.

### LDM
- Separate hash table, step grid, single-slot frontier
- Enabled for Balanced/Neutron ≥ 8MiB
- Step = 2 (Balanced), 1 (Neutron); key = 8B (Balanced), 12B (Neutron)
- `looks_promising()` heuristic avoids building on random data

### Entropy Coding
- Table-based rANS, branch-light hot loop
- Two-pass encode (estimate → build → encode)
- `estimate_hist` uses cheap parse (depth=2/6, no LDM)
- Literal contexts: 1/3/4 bits (Fast/Balanced/Neutron)
- Offset contexts: order-1 by `off_ctx(prev_off)`
- `price_off_avg` = context-weighted mean (DP doesn't track prev_off)

### Dictionaries
- 2 built-in: text (code), prose (docs)
- Trainer = greedy frequent n-gram, `df * (len - 2.5)` scoring
- 64 KiB target, min_docs=2, n-gram 4..48
- Dictionary = prefix to match finder buffer
- `DICT_FINGERPRINT` TLV (8B) for mismatch detection

### Parallelism
- `PARALLEL_THRESHOLD = 4MiB` (below: single-threaded)
- Chunk size: 2/4/8 MiB (Fast/Balanced/Neutron)
- 64 KiB alignment for hash chain alignment
- Verify on by default (round-trip correctness > performance)

### Non-Goals
- No real media pipelines (stubs only)
- No GUI / network / encryption
- No `std::simd` / nightly features — must compile on Rust stable
- No COVER trainer (greedy n-gram is sufficient for v0.1)

---

## Improvement Ideas (All, Deduplicated)

### Entropy Coder

| # | Idea | Impact | Status |
|---|------|--------|--------|
| E1 | **SIMD rANS decode** — 4-8 interleaved streams, branch-free renormalize | 3-5x decode | TODO |
| E2 | **Interleaved rANS encode** — 4-way interleaving for ILP in hot loop | 2x compress | TODO |
| E3 | **tANS for flag stream** — 8-symbol alphabet ideal for tabled ANS | +1% ratio, faster | TODO |
| E4 | **Order-2 literal contexts for Neutron** — 6-8 context bits (prev 2 bytes + flag) | +2-4% ratio | TODO |
| E5 | **Context mixing (PAQ-lite) for literals** — mix 2-3 weak contexts with learned weights | +3-7% on text | TODO |
| E6 | **RLE-aware literal precode** — detect runs, code (byte, count) instead of N literals | +1-3% on runs | TODO |
| E7 | **Offset context by match length** — long matches skew far, short skew near | +1-2% ratio | TODO |
| E8 | **Length context by match kind (rep vs new)** — different distributions | +1% ratio | TODO |
| E9 | **16-bit rANS precision option** — `SCALE_BITS=16` for large chunks | +0.5-1% ratio | TODO |
| E10 | **Compress model tables** — default-table fallback: 1 flag bit instead of full table | +0.2-0.5% small files | TODO |
| E11 | **Adaptive (single-pass) entropy coding** — forward-adaptive rANS with periodic resync | 1.5x compress | TODO |

### Match Finder

| # | Idea | Impact | Status |
|---|------|--------|--------|
| M1 | **Offset-shifted keys** — hash at `pos` AND `pos+k` (k=4..8); hit at `pos+k` = literals + long match | +5-15% repetitive | TODO |
| M2 | **Multiple key lengths (4B + 8B tables)** — short table catches what 8B misses | +2-5% ratio | TODO |
| M3 | **Suffix array for Neutron** — exact longest match, no chain-depth cutoff | +2-4% repetitive | TODO |
| M4 | **Lazy + optimal hybrid** — lazy prefilter marks "easy" regions, DP only on hard windows | +1% ratio | TODO |
| M5 | **Rep-aware candidate boosting** — test rep distances before chain walk | Speed | TODO |
| M6 | **32-byte long-match fast path** — memcmp-style 32B compare before 8B loop | Speed | TODO |
| M7 | **Warm tables across chunks** — carry last N KiB of match history across boundaries | +0.5-1% ratio | TODO |
| M8 | **Content-defined chunking** — split at low-entropy boundaries (Rabin) instead of fixed sizes | +1-3% ratio | TODO |
| M9 | **Dictionary key deduplication** — skip re-inserting identical dict keys | Speed | TODO |

### Parser

| # | Idea | Impact | Status |
|---|------|--------|--------|
| P1 | **k-best DP states (rep-exact parsing)** — carry K rep states instead of one approximation | +1-3% ratio | TODO |
| P2 | **True order-1 offset pricing in DP** — track `prev_off` in DP state | +1-2% ratio | TODO |
| P3 | **Optimal parsing for Balanced** — run DP at Balanced effort with fewer candidates | +2-3% ratio | DONE (level ≥ 4) |
| P4 | **Bidirectional DP** — forward-backward pass to fix horizon effects at DP_BLOCK boundaries | +0.5-1% ratio | TODO |
| P5 | **Learned price corrections** — calibrate `price_*` against actual rANS output sizes | +1-2% ratio | TODO |
| P6 | **Adaptive probe set** — scale `probe_lengths` with remaining length and level | +0.5% ratio | TODO |
| P7 | **2-ahead lazy (lazier)** — look two positions ahead | +1-2% on text | TODO |
| P8 | **Nice-length early exit per level** — skip DP/chain walk once match exceeds nice length | Speed | TODO |
| P9 | **Block splitting by segment (Brotli-style)** — choose mode/params per segment | +3-8% ratio | TODO |
| P10 | **Fractional-bit DP with real rANS prices** — price with exact built tables | +0.5% ratio | TODO |

### LDM

| # | Idea | Impact | Status |
|---|------|--------|--------|
| L1 | **LDM below 8 MiB (adaptive threshold)** — enable when estimator sees long-range structure | +1-5% mid-size | TODO |
| L2 | **Backward match extension for LDM** — extend LDM hits backward to true start | +1-2% ratio | TODO |
| L3 | **Multi-grid LDM (several steps)** — 2-3 step grids catch periods single grid aliases | +1% ratio | TODO |
| L4 | **LDM with offset-shifted keys** — same idea as M1 for LDM table | +1-2% ratio | TODO |
| L5 | **Content-defined LDM anchors (Rabin)** — anchor on content fingerprints | +2-4% big files | TODO |
| L6 | **LDM hit coalescing** — merge adjacent LDM hits into one token | +0.5% ratio | TODO |

### Dictionaries

| # | Idea | Impact | Status |
|---|------|--------|--------|
| D1 | **Real COVER trainer (suffix-array)** — proper COVER with segment-growth accounting | +5-10% with dict | TODO |
| D2 | **Per-content-type dictionaries** — ship code, prose, binary, csv dicts | Ratio | TODO |
| D3 | **Auto-dictionary selection** — compress sample with each dict, keep best | +2-5% ratio | TODO |
| D4 | **Dictionary slicing per chunk** — use only relevant dict slice per chunk | Speed | TODO |
| D5 | **Dictionary prime for offset/length models** — like dict-primed literals but for offsets | +0.5% ratio | TODO |
| D6 | **Dictionary diffs (delta vs built-in)** — ship 1 KiB diffs instead of 64 KiB | QoL | TODO |
| D7 | **Word-level dictionary tokens** — multi-byte common words as single symbols | +2-4% on text | TODO |
| D8 | **Self-dictionary (train from file itself)** — first MB trains dict applied to rest | +5-15% big files | TODO |

### Prefilters & Transforms

| # | Idea | Impact | Status |
|---|------|--------|--------|
| T1 | **BWT for text chunks** — Burrows-Wheeler + MTF + RLE before LZ | +5-10% on text | TODO |
| T2 | **Generalized stride delta** — extend stride detection to any smooth data | Ratio | TODO |
| T3 | **BCJ filter (x86/ARM)** — convert relative addresses to absolute | +5-15% on executables | TODO |
| T4 | **Word-tokenizing text transform** — split words/punctuation into separate streams | +3-6% on prose | TODO |
| T5 | **RLE prefilter for runs** — collapse long runs pre-LZ | +2-5% on runs | TODO |
| T6 | **Bit-plane separation for media** — separate MSB/LSB planes | Ratio on media | TODO |
| T7 | **Palette detection for images** — detect ≤256 colors, map to indices | Ratio on images | TODO |
| T8 | **PNG-style row filters for 2D data** — Sub/Up/Average/Paeth predictors | Ratio on images | TODO |

### Format & Container

| # | Idea | Impact | Status |
|---|------|--------|--------|
| F1 | **Cross-chunk (linked) blocks option** — allow matches across chunk boundaries | +1-2% ratio | TODO |
| F2 | **Shared model tables across chunks** — 1-bit flag "same as last" | +0.5-1% small files | TODO |
| F3 | **Delta-coded chunk table** — smaller headers on many-chunk files | Tiny ratio | TODO |
| F4 | **Seekable index** — periodic sync points for random access | QoL | TODO |
| F5 | **Streaming mode (unknown size)** — emit chunks without knowing total size | QoL | TODO |
| F6 | **Extended repeat slots (8 reps)** — 8 repeat offsets for highly periodic data | +0.5% ratio | TODO |

### Speed & Parallelism

| # | Idea | Impact | Status |
|---|------|--------|--------|
| S1 | **Parallel match finder (sharded tables)** — shard hash tables by hash prefix | 2-4x compress | TODO |
| S2 | **Zero-copy pipeline** — slice-based buffers, no concat/copy between stages | Speed | TODO |
| S3 | **Parse+encode pipelining** — overlap DP parse of block N+1 with rANS encode of block N | Speed | TODO |
| S4 | **Tiny-input fast path (fixed tables)** — skip model estimation under ~4 KiB | Speed | TODO |
| S5 | **PGO + LTO release builds** — profile-guided optimization on benchmark corpus | 10-20% speed | TODO |

### Smart Engine Thinking (SET)

| # | Idea | Impact | Status |
|---|------|--------|--------|
| SET1 | **Feature extraction** — analyze first 64KB: entropy, match density, periodicity, data type | Foundation | TODO |
| SET2 | **Strategy registry** — each technique behind common interface (LzRans, BwtRans, DeltaRleRans, BcjLzRans, RleRans, DictLzRans, Store) | Foundation | TODO |
| SET3 | **Strategy selector** — map features to strategies | Core | TODO |
| SET4 | **Trial compressor** — try 2-3 strategies on 256KB sample, pick smallest | Core | TODO |
| SET5 | **Suffix Automaton for Neutron** — exact optimal parsing, O(n) build, ~16MB per 8MB chunk | Beats xz repetitive | TODO |

### Correctness & UX

| # | Idea | Impact | Status |
|---|------|--------|--------|
| C1 | **Proptest fuzz suite** — property tests: random inputs round-trip in every mode/level/dict/filter | QoL | TODO |
| C2 | **Differential fuzzing vs zstd** — same input, compare decoded bytes under mutation | QoL | TODO |
| C3 | **`implode doctor`** — per-chunk cost breakdown + diagnosis | QoL | TODO |
| C4 | **Auto mode selection** — sample input, pick mode/level/dict automatically | QoL | TODO |
| C5 | **WASM decompression target** — browser-side .vdx decode | QoL | TODO |

---

## Implementation Order

Work through in this sequence. Each is independent enough to land separately.

**Phase 1 — Speed (biggest gap)**:
1. E1 + E2: SIMD rANS (4-way interleave decode + encode)
2. S1: Parallel match finder (sharded tables)
3. S5: PGO + LTO release builds

**Phase 2 — Ratio on repetitive (3.8x gap)**:
4. M1: Offset-shifted keys
5. SET5: Suffix Automaton for Neutron
6. P1: k-best DP states (rep-exact parsing)

**Phase 3 — Ratio on text (31% gap)**:
7. T1: BWT for text chunks
8. E5: Context mixing (PAQ-lite) for literals
9. P7: 2-ahead lazy parser
10. E4: Order-2 literal contexts for Neutron

**Phase 4 — SET (unique differentiator)**:
11. SET1: Feature extraction
12. SET2: Strategy registry
13. SET3: Strategy selector
14. SET4: Trial compressor

**Phase 5 — Remaining ideas**:
15. All remaining E/M/P/L/D/T/F/S/C ideas in priority order

---

## Code Conventions

### Style
- Rust edition 2021, stable only (no nightly features)
- `opt-level = 3`, `lto = "fat"`, `codegen-units = 1` in release
- Extensive doc comments on all public items (see existing code for style)
- Module-level `//!` docs explaining the "why"
- Function-level `///` docs with examples where non-obvious

### Safety
- `unsafe` only for `read_unaligned` in match comparison hot loops
- All unsafe blocks must have a SAFETY comment
- No `std::simd` (not on stable yet)

### Testing
- **118+ tests must pass** before any change lands
- Run: `cargo test --workspace --release`
- Every new feature needs unit tests
- Round-trip tests are mandatory (compress → decompress → compare)
- Property tests with `proptest` for fuzz coverage
- Corruption detection tests (bit flips, truncation)

### Benchmarking
- Run: `cargo test --release -p implode-core --lib bench`
- Compare against zstd (levels 1,3,9,12,19) and xz (-6, -9, -9e)
- Log every result in `BENCHMARKS.md` (append-only)
- Never claim improvement without benchmark proof

### Documentation
- Update `DECISIONS.md` for every design choice
- Update `BENCHMARKS.md` with every benchmark run
- Update `FORMAT.md` if the container format changes

---

## Critical Invariants

1. **Round-trip correctness above all**: every change must pass all tests
2. **Backward compatibility**: old `.vdx` files must still decompress
3. **No silent corruption**: `verify = true` by default
4. **Chunk independence**: each chunk decodes independently (parallel decode)
5. **Model wire format**: frequency tables are delta-coded varints, must stay stable
6. **rANS invariants**: state bounds, renorm thresholds, reversed encoding — see `rans.rs` docs
7. **Do NOT re-add `BtMatchFinder`**: removed 2026-09-28, degenerate BST by construction

---

## Success Criteria

**Beat zstd** (not just tie):
- Speed: within 2x of zstd/3 on text
- Ratio: within 1.5x of zstd/9 on text
- Repetitive: within 2x of zstd/3

**Beat xz** on ratio:
- Text: BWT + context mixing
- Repetitive: SAM + optimal parse

**Unique selling point**:
- SET: no other compressor auto-selects algorithms per file

---

## Notes for the Agent

- Run tests after EVERY change: `cargo test --workspace --release`
- Benchmark after every significant change: `cargo test --release -p implode-core --lib bench`
- If a change doesn't help, revert it — don't keep code for its own sake
- The engine values correctness over performance — never trade correctness for speed
- When in doubt, read `DECISIONS.md` — it explains why things are the way they are
- `BtMatchFinder` was removed for being O(n²) — hash chain is strictly better
- Multi-salt hash tables do NOT match differing bytes — offset-shifted keys are the fix for that
