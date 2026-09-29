# Practical Ideas — Cycle 1

Generated from BENCHMARKS.md, workflow.state, IDEAS.md, and bench_final.md.
Current gaps: text 0.1246 vs zstd/3 0.1243 (need to BEAT), repetitive 0.020 vs zstd/3 0.013 (1.5x worse), speed ~4x slower.

---

## Idea 1: Offset Delta Coding for Repetitive Data

**Rationale**: The repetitive corpus ("line N: the quick brown fox..." x 50000) has a constant offset (the line length) for nearly every match. Currently we code absolute offsets via order-1 contexts (6 rows x 224 symbols). For repetitive data, the offset distribution is extremely concentrated — most matches use the same offset. Coding `delta = current_off - prev_off` instead of absolute offset would turn a ~8-12 bit symbol into a 1-bit "same as last" flag for the vast majority of matches. The repetitive gap is 1.5x (0.020 vs 0.013), and this directly targets the encoding efficiency per match, which BENCHMARKS.md identifies as the root cause ("the remaining 3-4x gap to xz on repetitive is encoding efficiency per match, not match discovery").

**Expected impact**: 10-20% on repetitive ratio (0.020 → 0.016-0.018), neutral on text (gated). This is the highest-impact idea for the biggest gap.

**Approach**:
1. Add a `prev_off` field to the offset encoder/decoder state
2. For each offset symbol, first code a 1-bit flag: "same as prev_off" (delta=0) or "different"
3. If "different", code the delta value (which is smaller than absolute offset, so fewer bits)
4. Gate behind a per-chunk flag: if the estimate pass detects >50% of matches share the same offset, enable delta coding; else use absolute
5. The gate flag rides in the chunk header (1 bit in the existing flags byte)

**Files to touch**: `offset.rs` (encoder/decoder), `histogram.rs` (estimate pass detection), `chunk.rs` (header flag), `models.rs` (delta context)

**Risk**: Delta coding adds a branch in the hot loop. If the gate is wrong (non-repetitive data), the flag bit costs 1 bit per match with no savings. The estimate pass must be accurate. Wire format change needs a chunk version bump with v2/v3 golden tests.

---

## Idea 2: 3-Ahead Lazy for Balanced

**Rationale**: P7 (2-ahead lazy) already landed: level 3 text -1.3%, beating zstd/3 outright. The lazy parser currently looks ahead `lazy_ahead` positions (1 or 2). Extending to 3-ahead is a trivial change with diminishing but real returns. The #25 data shows optimal DP (which is effectively N-ahead) gives +7.6% on text — every step toward more lookahead captures part of that gap. We're only 0.3% behind zstd/3 on text (0.1246 vs 0.1243); this small push could put us clearly ahead.

**Expected impact**: 0.3-0.8% on text ratio (0.1246 → 0.1236-0.1242), clearly beating zstd/3. Neutral on repetitive (already at 2-ahead there).

**Approach**:
1. Change `lazy_ahead` for Balanced from 2 to 3 at level >= 3
2. The lazy loop already iterates `1..=lazy_ahead` — no structural change needed
3. Add a unit test proving level 0-2 output is byte-identical
4. Benchmark at level 3 on text and repetitive

**Files to touch**: `config.rs` (lazy_ahead value), `parser.rs` (if any hardcoded assumptions about max lookahead)

**Risk**: Minimal — this is a one-line config change building on proven machinery. The only risk is that 3-ahead might slightly hurt repetitive (2-ahead already showed +0.5% there), but the gate at level >= 3 means level 0 is unaffected.

---

## Idea 3: Uniform Sampling for Estimate Pass

**Rationale**: The profile (BENCHMARKS.md 2026-09-28) shows hist-estimate at 44ms of 109ms total serial compress time — it's the single largest cost. Sampled estimation (256 KiB prefix) was tried and reverted because the prefix misprices periodic data (+13% repetitive). But *uniform* sampling (every Nth byte throughout the file) avoids the prefix bias: it sees the whole file's structure, just at lower resolution. With PARALLEL_THRESHOLD and PGO already landed, the estimate pass is the next speed bottleneck. Cutting it 3-4x would bring text from ~60ms to ~30ms, closing the speed gap to zstd/3 (15ms) significantly.

**Expected impact**: 2-3x faster estimate pass (44ms → 12-15ms), ~30% faster overall compress on text. Ratio impact expected <0.5% (sampling loses some match diversity in the model).

**Approach**:
1. In `estimate_hist`, instead of processing every byte, process every 4th byte (stride=4)
2. The estimate pass already uses a cheap parse (depth=2/6, no LDM) — stride sampling composes with this
3. Scale histograms by 4x after sampling to maintain correct frequency estimates
4. Gate: only sample for chunks > 256 KiB (small chunks need exact models)
5. A/B test stride=2 vs stride=4 vs stride=8

**Files to touch**: `histogram.rs` (estimate pass), `config.rs` (stride parameter), `parser.rs` (estimate parse loop)

**Risk**: Sampled models may miss short-range structure that the full parse exploits, leading to worse prices and suboptimal parse decisions. The 256 KiB prefix experiment showed +2% text / +13% repetitive — uniform sampling should be much better but needs careful A/B. If ratio regresses >1%, revert.

---

## Idea 4: Warm Hash Tables Across Chunks

**Rationale**: Currently each chunk starts with fresh hash tables and rep offsets. For multi-chunk files (text corpus is 1.8 MB = 1 chunk at Balanced, but larger files would be multi-chunk), the first ~64 KiB of each chunk can't find matches in the previous chunk's data. The S1 parallel parse already uses a 64 KiB read-only history tail for windows — the same principle applies across chunks. BENCHMARKS.md notes "rep resets are irreducible" for parallel windows, but cross-chunk history is different: the decoder already has the previous chunk's data (it decoded it), so no format change is needed — only the encoder's search history needs to extend.

**Expected impact**: 0.5-1% on multi-chunk files (chunks > 8 MiB). Neutral on single-chunk files. Low risk, safe win.

**Approach**:
1. After processing chunk N, copy the last 64 KiB of the output buffer into chunk N+1's match finder as read-only history
2. The match finder's `insert_all` already accepts a history prefix (used by S1 windows) — reuse this
3. Rep offsets reset at chunk boundaries (decoder-scoped, irreducible) — only the hash table carries over
4. The decoder already has the previous chunk in its output buffer, so decode is unchanged
5. Gate: only for chunks after the first, only when chunk size > 1 MiB

**Files to touch**: `matcher.rs` (history prefix), `pipeline.rs` (chunk loop), `config.rs` (history size parameter)

**Risk**: The match finder must handle the history prefix correctly (no inserts into history, only lookups). The S1 window code already does this, so the machinery exists. Risk is low but the gain is also small — this is a polish item.

---

## Idea 5: Adaptive Probe Set by Match Density

**Rationale**: The current `probe_lengths` are fixed (3..8, max, max-1, powers of 2) regardless of data type. For repetitive data, short probes (3-8) dominate — the match is always at the same offset. For text, longer probes (32-128) are more common. The estimate pass already computes match density (matches / total bytes). Scaling the probe set based on density would: (a) reduce chain walks on repetitive data (speed), (b) improve match quality on text (ratio). This is related to P6 (adaptive probe set) but grounded in the measured match density from the estimate pass.

**Expected impact**: 0.3-0.8% on text ratio, 5-10% faster parse on repetitive (fewer chain walks). Moderate complexity.

**Approach**:
1. After the estimate pass, compute `match_density = matched_bytes / total_bytes`
2. If `match_density > 0.9` (repetitive): use probe set [3, 4, 5, 6, 7, 8] only — skip long probes
3. If `match_density < 0.5` (text): use probe set [3, 4, 5, 6, 7, 8, 16, 32, 64, max] — full set
4. In between: interpolate
5. Pass the probe set to the parser via `ParseParams`
6. A/B test the density thresholds

**Files to touch**: `config.rs` (probe_lengths function), `parser.rs` (probe set plumbing), `histogram.rs` (match density computation)

**Risk**: The probe set interacts with the DP's candidate generation — changing it may affect DP quality in unpredictable ways. The #25 data showed DP rep-approximation already loses to lazy on periodic; fewer probes might make this worse. Needs careful A/B with both lazy and DP parsers.

---

## Summary — Ordered by Expected Impact

| # | Idea | Target | Expected Ratio | Expected Speed | Risk |
|---|------|--------|---------------|----------------|------|
| 1 | Offset delta coding | Repetitive | -10-20% | Neutral | Medium (wire change) |
| 2 | 3-ahead lazy | Text | -0.3-0.8% | Neutral | Low (config change) |
| 3 | Uniform sampling | Speed | <+0.5% | -30% compress | Medium (ratio risk) |
| 4 | Warm tables | Multi-chunk | -0.5-1% | Neutral | Low (machinery exists) |
| 5 | Adaptive probes | Both | -0.3-0.8% | -5-10% parse | Medium (DP interaction) |

**Recommended order**: 2 (trivial, immediate text win) → 3 (big speed win) → 1 (big repetitive win) → 5 → 4.
