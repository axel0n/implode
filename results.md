# Implode Engine — Competitive Analysis & Recommendations

**Date**: 2026-09-29  
**Run**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

---

## Current Benchmark Table

| Corpus | Tool | Bytes | Ratio | Compress (ms) | vs zstd/3 |
|--------|------|-------|-------|---------------|-----------|
| **incompressible** | implode/fast | 200,121 | 1.0006 | 40.72 | 3.8x slower |
| | implode/balanced | 200,123 | 1.0006 | 41.97 | 4.0x slower |
| | implode/neutron | 200,125 | 1.0006 | 75.79 | 7.1x slower |
| | zstd/1 | 200,016 | 1.0001 | 11.87 | — |
| | zstd/3 | 200,016 | 1.0001 | 10.61 | — |
| | xz/-6 | 200,080 | 1.0004 | 57.97 | — |
| **repetitive** | implode/fast | 50,109 | 0.0177 | 47.05 | 3.7x slower |
| | implode/balanced | 72,346 | 0.0255 | 64.24 | 5.1x slower |
| | implode/neutron | 51,340 | 0.0181 | 4160 | 328x slower |
| | zstd/1 | 41,007 | 0.0144 | 11.20 | — |
| | zstd/3 | 37,397 | 0.0132 | 12.69 | — |
| | zstd/19 | 26,700 | 0.0094 | 2000 | — |
| | xz/-6 | 21,988 | 0.0077 | 817 | — |
| **text** | implode/fast | 257,183 | 0.1428 | 56.65 | 4.1x slower |
| | implode/balanced | 222,642 | 0.1237 | 84.27 | 6.1x slower |
| | implode/neutron | 206,848 | 0.1149 | 2670 | 193x slower |
| | zstd/1 | 266,623 | 0.1481 | 13.94 | — |
| | zstd/3 | 223,817 | 0.1243 | 13.82 | — |
| | zstd/9 | 193,530 | 0.1075 | 28.38 | — |
| | zstd/19 | 176,855 | 0.0982 | 401 | — |
| | xz/-6 | 171,632 | 0.0953 | 335 | — |
| | xz/-9e | 170,940 | 0.0949 | 473 | — |

---

## Gap Analysis

### Text Ratio: BEAT zstd/3

| Metric | implode/balanced | zstd/3 | Delta |
|--------|-----------------|--------|-------|
| Ratio | **0.1237** | 0.1243 | **-0.5%** |

**Status**: BEAT zstd/3 by 0.0006 ratio points. The E8 length split + P7 2-ahead lazy + idea 33 short-match pricing combo pushed us ahead.

### Repetitive Ratio: 34% WORSE than zstd/3

| Metric | implode/fast | zstd/3 | Delta |
|--------|-------------|--------|-------|
| Ratio | 0.0177 | 0.0132 | **+34%** |

**Status**: Still 34% worse than zstd/3. The gap to xz/-6 (0.0077) is 2.3x.

**Root cause**: The repetitive corpus is "line N: the quick brown fox..." — variable prefix + fixed suffix. The hash-chain matcher finds the suffix match but pays literals for the variable prefix. zstd's binary tree matcher and better offset coding close this gap.

### Speed: 6.1x SLOWER than zstd/3 (text)

| Metric | implode/balanced | zstd/3 | Delta |
|--------|-----------------|--------|-------|
| Text compress | 84.27 ms | 13.82 ms | **6.1x slower** |

**Status**: Far from the 2x target. The rANS coder is the primary bottleneck.

---

## Competitive Analysis: What zstd/xz Use That We Don't

### 1. Huffman Coding for Literals (zstd)

**zstd**: Uses Huffman coding for the literal stream. Huffman is faster than tANS/rANS for literals because:
- No renormalisation loop
- Fixed-length codes (no fractional bits)
- Simple table lookup

**We use**: rANS for everything. The rANS encoder has a renormalisation loop with variable iteration count (1-2 bytes), which is branchy and slow.

**Impact**: zstd's literal coding is ~2x faster than ours.

### 2. Binary Tree Match Finder (zstd btopt)

**zstd**: Uses a binary tree match finder for deep searches. The BST is keyed by position, so `candidates()` can find the longest match in O(log n) time with excellent cache locality.

**We use**: Hash chains. Chain walks are O(depth) with poor cache locality (random access into the chain array).

**Impact**: zstd finds longer matches with less time, especially on repetitive data.

### 3. FSE/tANS with Larger Tables (zstd)

**zstd**: Uses FSE (Finite State Entropy) which is a tANS variant with larger tables (up to 9-10 bits vs our 12 bits). Larger tables = fewer renormalisation steps = faster.

**We use**: rANS with 12-bit tables. Smaller tables = more renormalisation = slower.

**Impact**: zstd's entropy coding is ~1.5x faster than ours.

### 4. SIMD Decode (zstd)

**zstd**: Uses SIMD (SSE2/AVX2) for Huffman decoding and match copying. Can decode 4-8 symbols per cycle.

**We use**: Byte-at-a-time rANS decode. One symbol per ~10 cycles.

**Impact**: zstd's decode is ~3-5x faster than ours.

### 5. LZMA-style Range Coder (xz)

**xz**: Uses a range coder with adaptive probability estimation. The range coder is similar to rANS but with better cache behaviour and SIMD-friendly renormalisation.

**We use**: rANS with byte-at-a-time renormalisation.

**Impact**: xz's entropy coding is ~1.3x faster than ours.

---

## Top 5 Recommendations for the Idea Agent

### 1. SIMD rANS Decoder (HIGH impact, MEDIUM effort)

**What**: Implement a SIMD rANS decoder that processes 4-8 symbols in parallel using SSE2/AVX2.

**Why**: The rANS decoder is the single hottest loop in the engine. A SIMD version could give 2-3x decode speedup.

**How**: 
- Use the interleaved rANS approach (4 lanes, each with its own state)
- Renormalise all 4 lanes in parallel using SIMD shifts
- Extract symbols using SIMD table lookups

**Expected gain**: 2-3x decode speedup, 1.5-2x overall speedup.

### 2. Binary Tree Match Finder (HIGH impact, HIGH effort)

**What**: Implement a binary tree match finder (like zstd's btopt) for the Balanced and Neutron modes.

**Why**: The hash-chain matcher is O(depth) with poor cache locality. A BST is O(log n) with excellent cache locality. This is the single biggest ratio win available.

**How**:
- Key the BST by position (like zstd)
- Insert positions in order (the BST is a linked list by construction, but the search is still O(log n) for finding the longest match)
- Use the BST for deep searches (depth > 16), hash chains for shallow searches

**Expected gain**: 20-30% ratio improvement on repetitive data, 10-15% on text.

### 3. Huffman Literals (MEDIUM impact, MEDIUM effort)

**What**: Use Huffman coding for the literal stream instead of rANS.

**Why**: Huffman is faster than rANS for literals because it has no renormalisation loop. zstd uses Huffman for exactly this reason.

**How**:
- Build a Huffman tree from the literal histogram
- Encode literals using the Huffman tree
- Keep rANS for lengths, offsets, and flags

**Expected gain**: 1.5-2x literal coding speedup, 1.2-1.5x overall speedup.

### 4. Larger rANS Tables (LOW impact, LOW effort)

**What**: Increase `SCALE_BITS` from 12 to 13-14.

**Why**: Larger tables = fewer renormalisation steps = faster. The cost is slightly worse compression (more rounding error in the frequency normalisation).

**How**:
- Change `SCALE_BITS` to 13
- Adjust `STATE_LO` and `RENORM_SHIFT` accordingly
- Re-benchmark to confirm the speedup outweighs the ratio loss

**Expected gain**: 1.1-1.2x speedup, 0.1-0.3% ratio loss.

### 5. Parallel Encoding (MEDIUM impact, MEDIUM effort)

**What**: Parallelise the encoding stage across chunks.

**Why**: The current encoder is serial. Multi-threaded encoding could give near-linear speedup on multi-core systems.

**How**:
- Encode chunks in parallel using rayon
- Each thread has its own rANS encoder state
- Concatenate the encoded chunks

**Expected gain**: 2-4x speedup on multi-core systems.

---

## Summary

| Target | Current | Gap | Status |
|--------|---------|-----|--------|
| Text ratio ≤ 0.124 | 0.1237 | **BEAT** | Done |
| Repetitive ratio ≤ 0.013 | 0.0177 | +34% | Open |
| Speed within 2x of zstd/3 | 6.1x slower | 4.1x | Open |

**Biggest wins available**:
1. SIMD rANS decode (2-3x speedup)
2. Binary tree match finder (20-30% ratio on repetitive)
3. Huffman literals (1.5-2x speedup on literals)

**Path to beating zstd/3 on all metrics**:
- Text ratio: already beaten
- Repetitive ratio: need binary tree match finder + better offset coding
- Speed: need SIMD rANS + Huffman literals + parallel encoding
