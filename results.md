# Implode Engine — Competitive Analysis & Recommendations

**Date**: 2026-09-29  
**Run**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

---

## Current Benchmark Table

| Corpus | Tool | Bytes | Ratio | Compress (ms) | vs zstd/3 |
|--------|------|-------|-------|---------------|-----------|
| **incompressible** | implode/fast | 200,121 | 1.0006 | 43.41 | 4.0x slower |
| | implode/balanced | 200,123 | 1.0006 | 48.21 | 4.4x slower |
| | implode/neutron | 200,125 | 1.0006 | 104.30 | 9.7x slower |
| | zstd/1 | 200,016 | 1.0001 | 10.79 | — |
| | zstd/3 | 200,016 | 1.0001 | 14.14 | — |
| | xz/-6 | 200,080 | 1.0004 | 67.77 | — |
| **repetitive** | implode/fast | 50,110 | 0.0177 | 46.61 | 3.3x slower |
| | implode/balanced | 72,347 | 0.0255 | 66.29 | 4.7x slower |
| | implode/neutron | 51,077 | 0.0180 | 4,780 | 361x slower |
| | zstd/1 | 41,007 | 0.0144 | 14.25 | — |
| | zstd/3 | 37,397 | 0.0132 | 15.88 | — |
| | zstd/19 | 26,700 | 0.0094 | 2,110 | — |
| | xz/-6 | 21,988 | 0.0077 | 930.98 | — |
| **text** | implode/fast | 257,186 | 0.1428 | 64.98 | 4.6x slower |
| | implode/balanced | 222,645 | **0.1237** | 88.86 | 6.1x slower |
| | implode/neutron | 206,856 | 0.1149 | 3,160 | 216x slower |
| | zstd/1 | 266,623 | 0.1481 | 14.14 | — |
| | zstd/3 | 223,817 | 0.1243 | 14.67 | — |
| | zstd/9 | 193,530 | 0.1075 | 30.54 | — |
| | zstd/19 | 176,855 | 0.0982 | 962.31 | — |
| | xz/-6 | 171,632 | 0.0953 | 564.60 | — |
| | xz/-9e | 170,940 | 0.0949 | 706.51 | — |

---

## Gap Analysis

### Text Ratio: BEAT zstd/3

| Metric | implode/balanced | zstd/3 | Delta |
|--------|-----------------|--------|-------|
| Ratio | **0.1237** | 0.1243 | **-0.5%** |

**Status**: BEAT zstd/3 by 0.0006 ratio points. The v3 length codes + E8 length split + P7 2-ahead lazy + idea 33 short-match pricing combo pushed us ahead. Target ≤ 0.124 met.

### Repetitive Ratio: 34% WORSE than zstd/3

| Metric | implode/fast | zstd/3 | Delta |
|--------|-------------|--------|-------|
| Ratio | 0.0177 | 0.0132 | **+34%** |

**Status**: Still 34% worse than zstd/3. The gap to xz/-6 (0.0077) is 2.3x. Target ≤ 0.013 not met.

**Root cause**: The repetitive corpus is "line N: the quick brown fox..." — variable prefix + fixed suffix. The hash-chain matcher finds the suffix match but pays literals for the variable prefix. zstd's binary tree matcher and better offset coding close this gap.

**Key insight**: The variable prefix "line N: " is 8 bytes. If we hash at `pos+8` instead of `pos`, we skip the prefix and find the common suffix directly. This is the offset-shifted keys idea (M1), which was reverted because the gain rule was bit-blind — but the mechanism is sound.

### Speed: 6.1x SLOWER than zstd/3 (text)

| Metric | implode/balanced | zstd/3 | Delta |
|--------|-----------------|--------|-------|
| Text compress | 88.86 ms | 14.67 ms | **6.1x slower** |

**Status**: Far from the 2x target. The parse stage is the bottleneck, not the entropy coder.

**Profile** (from 2026-09-28, Balanced 1.8 MB text):
- hist-estimate: 44 ms (55%)
- parse: 59 ms (74% cumulative)
- encode: 6 ms (7.5%)

The rANS coder is only 5% of compress time. SIMD rANS won't help much — the parse is what needs to be faster.

**Key insight**: The `estimate_hist` function is 55% of compress time. It calls `parse_greedy` with a cheap config (depth=2 or 6). Optimizing the shared parse loop (recommendations 1 and 2) would speed up both the estimate and the real parse.

---

## Code Analysis: Optimization Opportunities

### 1. Allocation Hotspot in `candidates()` (matcher.rs:374-443)

**The problem**: Every call to `candidates()` allocates:
- `Vec<Match>` for the output
- `Vec<u32>` for `seen` (deduplication)

For a 1.8 MB text with ~100K positions, that's ~200K allocations. The `best_match()` function calls `candidates(pos, 1)` which allocates even for a single candidate.

**The fix**: Use stack buffers `[Match; 16]` and `[u32; 16]` for the common case. Only allocate if the stack buffer overflows. This is a pure optimization with no semantic change.

**Expected gain**: 10-20% parse speedup, 5-10% overall speedup.

### 2. Byte-at-a-time `rep_lengths()` (generic.rs:1635-1652)

**The problem**: The `rep_lengths()` function compares bytes one at a time:
```rust
while l < n && buf[a + l] == buf[pos + l] {
    l += 1;
}
```

This is called 4 times per position (once per repeat offset). For repetitive data where rep matches are common, this is a significant cost.

**The fix**: Use the same 32-byte fast path as `real_match_len()` and `compare()`. Read 8 bytes at a time, XOR, and check for mismatch.

**Expected gain**: 5-10% parse speedup on repetitive data.

### 3. `estimate_hist()` is 55% of compress time (generic.rs:1071-1117)

**The problem**: The estimator runs a full greedy parse with depth=2 (Fast) or depth=6 (Balanced/Neutron). For Balanced, this means walking 6 chain links per position — not much cheaper than the real parse at depth=8.

**The fix**: 
- For Fast mode (depth=2), the estimate is already cheap.
- For Balanced/Neutron, consider using depth=1 for the estimate (just 1 chain link). The models will be slightly less accurate, but the estimate is 55% of the time.
- Alternatively, use a sampled estimate (first 256 KiB) behind a homogeneity gate (SET1).

**Expected gain**: 20-30% overall speedup if estimate depth is reduced.

### 4. `parse_greedy_range()` calls `mf.advance(pos)` then `mf.best_match(pos)` (generic.rs:1331-1338)

**The problem**: `advance(pos)` inserts `pos` into the hash table, then `best_match(pos)` searches for matches at `pos`. But `best_match` calls `candidates` which calls `hash(pos)` again — the same hash that was just computed in `advance`.

**The fix**: Cache the hash from `advance` and pass it to `best_match`. This saves one hash computation per position.

**Expected gain**: 2-3% parse speedup.

### 5. `compare()` function has a branch on `off >= 8` (matcher.rs:298-360)

**The problem**: The `compare()` function has two paths: one for `off >= 8` (fast, 32-byte chunks) and one for `off < 8` (byte-at-a-time). The branch is predictable (most matches have `off >= 8`), but the byte-at-a-time path is slow for overlapping matches.

**The fix**: For `off < 8`, use a specialized overlapping compare that reads 8 bytes at a time from the source and handles the overlap correctly. This is what zstd does.

**Expected gain**: 1-2% parse speedup on data with many short-distance matches.

### 6. `copy_match()` is byte-at-a-time (generic.rs:2640-2663)

**The problem**: The `copy_match` function copies match bytes one at a time:
```rust
for i in 0..len as usize {
    let b = out[s + i];
    out.push(b);
}
```

For long matches (100+ bytes), this is a significant bottleneck. zstd uses SIMD for match copying.

**The fix**: For non-overlapping matches (`len < off`), use `ptr::copy_nonoverlapping` to copy the whole match at once. For overlapping matches, use `ptr::copy` (which handles overlap correctly). This is a pure optimization with no semantic change.

**Expected gain**: 2-5x match copying speedup, 10-20% decode speedup.

**Risk**: Low. Pure optimization, no semantic change. The overlapping case is already handled correctly by the stride loop.

### 7. Decode loop is inherently serial (generic.rs:2470-2580)

**The problem**: The decode loop processes one flag at a time, with each flag depending on the previous one (context bytes, rep state). This is inherent to the format and can't be parallelized.

**The fix**: The only way to speed up decode is to make each symbol decode faster:
- SIMD rANS decode (not possible on stable Rust)
- Huffman literals (faster than rANS for literals)
- Larger rANS tables (fewer renorm steps)

**Expected gain**: 1.5-2x decode speedup with Huffman literals + larger tables.

**Risk**: Medium. Requires a new entropy coder and a chunk-version gate.

---

## Competitive Analysis: What zstd/xz Use That We Don't

### 1. Binary Tree Match Finder (zstd btopt)

**zstd**: Uses a binary tree match finder for deep searches. The BST is keyed by *content* (the bytes at each position), not by position. This keeps the tree balanced even when positions are inserted in order.

**We use**: Hash chains. Chain walks are O(depth) with poor cache locality (random access into the chain array). The `candidates` function allocates a `Vec<Match>` per call and a `seen` vector per call.

**Why ours was removed**: Our `BtMatchFinder` was keyed by *position*, which is monotonically increasing — every bucket's tree was a linked list by construction. zstd keys by *content*, which is diverse, so the tree stays balanced.

**Impact**: zstd finds longer matches with less time, especially on repetitive data. This is the single biggest ratio win available for repetitive.

### 2. Huffman Coding for Literals (zstd)

**zstd**: Uses Huffman coding for the literal stream. Huffman is faster than tANS/rANS for literals because:
- No renormalisation loop
- Fixed-length codes (no fractional bits)
- Simple table lookup

**We use**: rANS for everything. The rANS encoder has a renormalisation loop with variable iteration count (1-2 bytes), which is branchy and slow.

**But**: 93% of text bytes are matches, so literal-side ratio optimizations have limited impact. Literal-side SPEED optimizations still matter because literals still take time to encode/decode.

### 3. FSE/tANS with Larger Tables (zstd)

**zstd**: Uses FSE (Finite State Entropy) which is a tANS variant with larger tables (up to 9-10 bits vs our 12 bits). Larger tables = fewer renormalisation steps = faster.

**We use**: rANS with 12-bit tables. Smaller tables = more renormalisation = slower.

**But**: SCALE_BITS 12→13 was reverted because it broke the wire format (idea 10). The honest version needs a chunk-version gate.

### 4. SIMD Decode (zstd)

**zstd**: Uses SIMD (SSE2/AVX2) for Huffman decoding and match copying. Can decode 4-8 symbols per cycle.

**We use**: Byte-at-a-time rANS decode. One symbol per ~10 cycles.

**But**: The E1+E2 interleaved rANS experiment was reverted because it lost 10% on decode. The per-symbol dispatch cost more than the overlapped div/mod saved.

### 5. LZMA-style Range Coder (xz)

**xz**: Uses a range coder with adaptive probability estimation. The range coder is similar to rANS but with better cache behaviour and SIMD-friendly renormalisation.

**We use**: rANS with byte-at-a-time renormalisation.

**Impact**: xz's entropy coding is ~1.3x faster than ours.

---

## Top 5 Recommendations for the Idea Agent

### 1. Offset-Shifted Keys (M1) — HIGH impact on repetitive, MEDIUM effort

**What**: Hash at `pos` AND `pos+k` (k=4..8) in the match finder. A hit at `pos+k` means "emit k literals, then a long match". This directly addresses the repetitive corpus's "line N: " variable prefix.

**Why**: The repetitive corpus is "line N: the quick brown fox..." × 50000. The variable prefix "line N: " is 8 bytes. If we hash at `pos+8`, we skip the prefix and find the common suffix directly. The match would be: 8 literals + 1 long match. This is a 8:1 ratio improvement on the prefix.

**How**:
- Add a second hash table keyed at `pos+8` (or `pos+4` for shorter prefixes)
- When the primary hash at `pos` finds nothing, try the secondary hash at `pos+8`
- If the secondary hits, emit 8 literals then the match
- Price the diverted match properly (the M1 revert was because the gain rule was bit-blind)

**Expected gain**: 20-40% ratio improvement on repetitive data. This is the single biggest win available.

**Risk**: Medium. The mechanism is sound but the implementation needs careful pricing. The M1 revert was due to a bit-blind gain rule, not a flaw in the concept.

### 2. Reduce Allocations in Parse Loop — HIGH impact on speed, LOW effort

**What**: The `candidates` function allocates a `Vec<Match>` and a `seen` vector per call. For a 1.8 MB text with ~100K positions, that's 200K allocations.

**Why**: Allocation is expensive. Each `Vec::new()` calls the allocator, which may lock a mutex. The parse loop is 74% of compress time.

**How**:
- Use a stack buffer `[Match; 16]` for candidates (the optimal parser uses at most 26)
- Use a small stack buffer for `seen` (at most 16 entries)
- Only allocate if the stack buffer overflows

**Expected gain**: 10-20% parse speedup, 5-10% overall speedup.

**Risk**: Low. Pure optimization, no semantic change.

### 3. Content-Keyed Binary Tree Match Finder — HIGH impact on repetitive, HIGH effort

**What**: Implement a binary tree match finder keyed by *content* (the bytes at each position), not by position. This is what zstd's btopt does.

**Why**: Our hash-chain matcher is O(depth) with poor cache locality. A BST keyed by content is O(log n) with excellent cache locality. The tree stays balanced because content is diverse.

**How**:
- Key the BST by the 8-byte content at each position (like zstd)
- Insert positions in order (the tree stays balanced because content is diverse)
- Use the BST for deep searches (depth > 16), hash chains for shallow searches
- Do NOT key by position (that's what made our BtMatchFinder O(n²))

**Expected gain**: 20-30% ratio improvement on repetitive data, 10-15% on text.

**Risk**: High. This is a significant change to the match finder. But the payoff is the biggest ratio win available.

### 4. Huffman Literals (E3) — MEDIUM impact on speed, MEDIUM effort

**What**: Use Huffman coding for the literal stream instead of rANS.

**Why**: Huffman is faster than rANS for literals because it has no renormalisation loop. zstd uses Huffman for exactly this reason. 93% of text bytes are matches, but the 7% literals still cost ~30% of the entropy coding time.

**How**:
- Build a Huffman tree from the literal histogram
- Encode literals using the Huffman tree
- Keep rANS for lengths, offsets, and flags
- Add a chunk-version gate for the new literal coding

**Expected gain**: 1.5-2x literal coding speedup, 1.1-1.3x overall speedup.

**Risk**: Medium. Requires a new entropy coder and a chunk-version gate.

### 5. Larger rANS Tables (E9) — LOW impact on speed, LOW effort

**What**: Increase `SCALE_BITS` from 12 to 13-14 behind a chunk-version gate (v4).

**Why**: Larger tables = fewer renormalisation steps = faster. The cost is slightly worse compression (more rounding error in the frequency normalisation).

**How**:
- Add a v4 chunk version with `SCALE_BITS=13`
- The encoder writes v4 for large chunks (> 1 MiB) where the table cost amortizes
- The decoder reads v1-v4

**Expected gain**: 1.1-1.2x speedup, 0.1-0.3% ratio loss.

**Risk**: Low. The idea 10 revert was because it broke the wire format without a version gate. With a gate, it's safe.

---

## Summary

| Target | Current | Gap | Status |
|--------|---------|-----|--------|
| Text ratio ≤ 0.124 | 0.1237 | **BEAT** | Done |
| Repetitive ratio ≤ 0.013 | 0.0177 | +34% | Open |
| Speed within 2x of zstd/3 | 6.1x slower | 4.1x | Open |

**Biggest wins available**:
1. Offset-shifted keys (M1) — 20-40% ratio on repetitive
2. Reduce allocations in parse loop — 5-10% speed
3. Content-keyed binary tree match finder — 20-30% ratio on repetitive
4. Huffman literals (E3) — 1.1-1.3x speed
5. Larger rANS tables (E9) — 1.1-1.2x speed

**Path to beating zstd/3 on all metrics**:
- Text ratio: already beaten
- Repetitive ratio: need offset-shifted keys (M1) + content-keyed BST
- Speed: need allocation reduction + Huffman literals + larger rANS tables

**Key insight**: "93% of text bytes are matches" means literal-side ratio optimizations are spent. The remaining gains are:
- Match-side ratio: better match finding (offset-shifted keys, BST)
- Match-side ratio: better offset coding (order-1 contexts, rep-aware)
- Speed: parse loop optimization (allocation reduction, cache locality)
- Speed: entropy coding (Huffman literals, larger tables)
