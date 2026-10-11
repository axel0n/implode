# MASTER PLAN: CRUSH ALL COMPETITION

## Targets (Non-Negotiable)
| Metric | Current | Target | Gap |
|--------|---------|--------|-----|
| **Decode Speed** | ~200 MB/s | **≥1 GB/s** | 5× |
| **C6-rep / C7 Speed** | 2.9× / 2.3× zstd/3 | **≤1.8×** | 40% faster |
| **C3 Text Ratio** | 0.1126 | **≤0.074** (beat xz -9e by 25%) | 34% better |
| **C5 Text Ratio** | 0.1126 | **≤0.080** (15% better than xz -9e) | 30% better |
| **C6-rep / C7 Speed** | 2.9× / 2.3× zstd/3 | **≤1.5×** | 40% faster |
| **C8 Decode** | ~200 MB/s | **≥1 GB/s** | 5× |

## PHASE 1: HUFFMAN LITERALS (Chunk v7) - Weeks 1-3
**Goal**: 3-5× decode speedup on text, unlock C8
- New chunk v7: Huffman literals + v7 ladder
- Dual decoder (Huffman + rANS fallback for ≤v6)
- Golden pair for v7

## PHASE 2: SIMD rANS DECODE - Weeks 2-4
**Goal**: 3-5x decode throughput via SIMD
- 4-way interleaved rANS with branch-free renorm
- Portable SIMD (std::simd) + fallback
- Chunk v8

## PHASE 3: HUFFMAN OFFSETS
**Target**: Offset stream = 40% of compressed size on repetitive
- Separate Huffman tables per offset context
- Chunk v8

## PHASE 4: DETERMINISTIC SHARDED MATCH FINDER
**Goal**: 2-4× speedup on repetitive, C6-rep/C7 ≤1.5× zstd/3
- Sharded hash tables by hash prefix (deterministic)
- Same threads → same bytes (hard requirement)
- Cross-thread synchronization for global rep state

## PHASE 5: C3/C5 TEXT BREAKTHROUGH
- Word-tokenizing transform (separate word/punct streams)
- Structured transform (JSON/XML/CSV detection)
- Suffix-array COVER trainer (idea #39)

---

## EXECUTION ORDER (Parallel where possible)

### WEEK 1-2: HUFFMAN LITERALS (Chunk v7)
- [ ] Design v7 chunk format (Huffman literals + v7 ladder)
- [ ] Implement Huffman literal encoder/decoder
- [ ] Dual decoder (Huffman + rANS fallback for ≤v6)
- [ ] Golden pair for v7
- [ ] Benchmark: target 3-5× decode speedup on text

## PHASE 2: SIMD rANS (Chunk v8)
- [ ] Portable SIMD rANS decoder (4-way interleaved)
- [ ] Branch-free renormalization
- [ ] Chunk v8 format
- [ ] Fallback to scalar for non-SIMD

## PHASE 3: HUFFMAN OFFSETS
- [ ] Per-context Huffman offset coding
- [ ] Chunk v9

## PHASE 4: SHARED HASH TABLES
- [ ] Sharded by hash prefix
- [ ] Deterministic: same threads → same bytes
- [ ] Cross-thread rep state sync

## PHASE 6: TEXT BREAKTHROUGH
- Word-tokenizing transform
- Suffix-array COVER trainer

---

## VERIFICATION GATES (Non-Negotiable)
After EACH phase:
- [ ] `cargo test --workspace --release` = 100% green
- [ ] `cargo test --workspace` = 100% green  
- [ ] Benchmark medians (5 runs) beat previous by ≥10%
- [ ] All golden files decode byte-identical
- [ ] Ratios byte-identical to previous (unless intentional improvement)

**STOP CONDITION**: All targets hit simultaneously. No partial credit.

---

## IMMEDIATE NEXT STEP: HUFFMAN LITERALS (Chunk v7)
Let me start implementing now.