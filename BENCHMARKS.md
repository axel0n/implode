# Benchmark Log

Append-only log of every benchmark run. Each entry: date, change, corpus, modes, results, analysis.

> Historical entries below reference removed scratch docs (`results.md`, `FORMAT.md`).
> Their surviving truth is in `DECISIONS.md`, `IDEAS.md`, and `prompt.md`; the wire format
> is defined by `implode-core/src/format.rs` + `pipeline/generic.rs` (chunk v1—v8).

---

## 2026-10-14: Pareto curve vs zstd, Phase 1 (report, no code change)

**Harness**: `scripts/pareto.ps1` (matrix) + `scripts/pareto_plot.ps1` (SVG + crossings),
`MANIFEST.sha256` (11 files, verified before every run; bench reads only those paths).
Single thread (affinity mask 0x4 = CPU 2, implode `-j1`, zstd `-T1`, xz is ST), headline
no-dict, median of 3 runs, every cell hash-roundtripped (script aborts on mismatch —
385/385 held). Implode Fast/Balanced/Neutron L0 vs zstd 1–19 + ultra 20–22
(`--long=27`) vs xz 1–9,9e. CSV+SVG in TEMP (regenerable, not committed).

**Where our curve crosses zstd's** (zstd-curve interpolation on bucket medians):
- **repetitive: outright WIN all modes** (0.0005–0.0006 @ 35–41 MB/s; zstd best 0.0094 —
  zstd cannot reach our size at any speed; at equal ~40 MB/s we are ~20× smaller).
- **prose fast/balanced: WIN-size** (0.4012/0.3911 vs zstd 0.4355/0.4106 at equal speed).
- **Everything else: zstd leads both ways** — mixed-text all modes, source, structured,
  prose-neutron, incompressible. Text neutron (0.1034 @ 0.6 MB/s) is dominated outright
  by zstd/22u (0.0981 @ 2.4) and xz/5 (0.0967 @ 5.0).

**Structural findings**:
- Small files (<10 KB): our fixed overhead (~150–300 B: 56 B header + TLV + table +
  model tables) vs zstd's ~20 B frame — ratio crushed before coding starts.
- Incompressible: 1.0006 vs 1.0001 (C9 marginal fail stands — 121 B header on 200 KB).
- Decode MB/s in this rig are spawn-diluted (~25–32 ms spawn vs ms-scale decodes);
  no decode conclusions drawn here — decode needs the in-process harness.
- Gaps: no executables anywhere in the repo (BCJ zone unmeasurable without adding
  files); no 10–100 KB structured sample; xz/8 text-decode cell (7.6 MB/s) looks like
  noise.
- Dict contamination note: `_dictsrc` samples are training data for the built-ins, but
  headline cells are no-dict so the split is clean by construction; applies to future
  dict-assisted columns (Phase 2E) only.
- Method deviation: 3-run medians, not 5 (matrix 385 cells; crossings are wide-margin,
  none borderline).

**Phase 2 attack order per the goal spec**: slow-end premise ("already beat -15..-22 on
ratio") is FALSE on text — zstd/19 and xz/5 dominate neutron outright. Closest zones:
prose fast/balanced (extend the WIN-size into WIN-speed via decode/encode speed) and
text (needs ratio: ~0.005–0.007 to reach zstd/19, ~0.009 to xz/9e).

---

---

## 2026-10-14: word-aware dictionaries — REVERTED (strict subset, cannot win)

**Built** (then fully reverted): `train_words()` (words + space-joined bigrams/trigrams as
candidates; same `df*(len-cost)` scoring and majority-fresh selection via an exact-motion
`assemble_payload`/`train_preamble` extraction) + `--dict-train --words` + 2 unit tests.

**Measured** (128 KiB, `_dictsrc/text`, text/all.bin, explicit `--dict`, `--no-verify`):
- id4 (rust): balanced **0.1064**, neutron **0.0979**.
- words128: balanced 0.1092 (**+2.6%**), neutron 0.1010 (**+3.2%**). LOSES both modes.
- raw128 retrain (same method/corpus): balanced 0.1064 — ties id4, confirming the
  refactor extraction was behavior-preserving.
- raw256 text+prose: balanced 0.1082 (worse), neutron 0.0991 (worse).

**Why it loses**: word-aligned candidates are a strict subset of raw substrings under
identical scoring — raw already considers every whole word, plus the indented
boilerplate (`    return`, `        let`) that actually matches source. Single-space
phrase normalization mismatches indented code. No scoring/allocation difference can
recover coverage that was excluded at the candidate stage.

**Verdict**: no new built-in id ships; id4 stands (three independent retrains fail to beat
it: words −2.6%, raw-retrain tie, raw256-broader worse). Fully reverted per §4 (no
half-states); 15 dict tests green. The dict track's remaining headroom is exotic
variants only (indentation-aware phrases — unmeasured, speculative).

---

---

## 2026-10-14: segment-adaptive probe — FLAT, v16 NOT built (all configs lose)

**Probe** (SPEC 2026-10-14, ran on `bae0331`, temporary env-gated code in `encode()`,
removed after): split the seq list into segments, re-encode the adaptive streams
(lit/len/rep/off, winner variant) per segment with fresh/warm/decayed models. Global
match history kept (seqs parsed once); only coder models reset. K=1 fresh reproduced
the shipped adaptive sizes exactly on every run (probe validated). Per-segment stream
framing varints + boundary bytes counted. Decode mirrored per segment with round-trip
asserts (no mismatches). Configs: fixed-count {4,8,16} × {fresh,warm,decayed},
fixed-256 KB-output × 3, content-adaptive (16 KB blocks, 64-bin hists, L1>0.6, cap 16)
× 3. Boundaries deterministic from seq index / output bytes / transmitted varints.

**Text/neutron** (153,816 seqs, lit mix3, single adaptive 121,186 B; every delta vs single):
- fixed4: fresh +5,915 / warm +77 / decayed +2,929
- fixed8: fresh +9,837 / warm +181 / decayed +5,486
- fixed16: fresh +14,627 / warm +383 / decayed +8,978
- byte256k (7 segs): fresh +7,154 / warm +154 / decayed +4,323
- adapt (3 segs, 2 cuts found): fresh +579 / warm +57 / decayed +326

**Text/balanced** (171,316 seqs, lit mix3, single 131,249 B): same shape —
fixed4 fresh +6,343 / warm +79; fixed16 fresh +15,804 / warm +379; byte256k warm +151;
adapt/warm +57 (best). **Best anywhere: +57 B (+0.04%).**

**Other content** (balanced): vector.rs (source, 59 KB, lit class): best fixed4/warm
+72 (+1.1%). alice29.txt (prose, 152 KB, lit mix3): best fixed4/warm +74 (+0.2%).
Cargo.toml (structured, 5 KB, lit class): best fixed4/warm +71 (+3.8% on a 1.9 KB base —
framing-dominated). Content-adaptive segmenter found 0 cuts on all three (2 on text):
at 16 KB granularity the content is homogeneous (or the 0.6 threshold is too strict —
moot, since even oracle boundaries via fixed splits show no prize).

**Speed**: warm ≈ single (framing overhead only); fresh slower (more flushes + restarts);
decayed pathologically slow (up to 167 ms — `decay()` walks 7.5 MB prob vecs per
segment; noted so no future build repeats it).

**Verdict** (spec rule: ≥3% to build): FLAT — best +0.04–0.2% on real files, every other
cell negative. Fresh-model restart cost (3–8%) dwarfs any specialization gain; warm ≈
single proves the adaptive models already generalize across the file. **v16 NOT built.**
Next per spec: word-aware built-in dict.

---

---

## 2026-10-14: trial-pruning for encode speed — KEPT (−19% text encode, bytes identical)

**Built**: gate the literal-coder trials by density (`rich_lits = n_lits >= 8192`).
Sparse chunks trial only class-adaptive (+ rANS/Huffman, cheap there and genuine winners
on repetitive data). Dense chunks skip rANS + Huffman lit trials (adaptive wins there in
every measured corpus) and skip the exact-single adaptive trial (the mixers blend it and
beat it wherever it beats class — v14 improved everywhere v13 had won). v13
exact-single remains decodable, just never newly written.

**Measured** (5-run medians, bench `compress_us`, same session A/B):
- text fast 71,943 → **58,411 (−18.8%)**, balanced 73,487 → **60,033 (−18.3%)**.
- Bytes byte-identical on every corpus × mode (text 216,985 / 200,145 / 186,217;
  rep 1,576 / 1,666 / 1,312; incomp identical) — the gates never skip a winner.
- 166 lib + 13 golden green both profiles; deterministic.

**Note**: honest no-dict baseline (post-honesty-fix). Speed criteria still deep red
(~5× vs zstd/3; adaptive per-bit coding dominates), but this recovers nearly a fifth of
encode time with zero ratio cost.

---

## 2026-10-14: harness-honesty correction — auto-dict back to opt-in (no code beyond defaults)

**Found**: `CompressOptions.auto_dict` defaulted `true` and CLI `--dict` defaulted `auto`,
so pinned bench `implode/*` rows were auto-selecting id 4 on text. That contradicts the
binding `DECISIONS.md` row (default-auto stays opt-in; pinned bench stays no-dict) and
makes every C3/C5 claim since `2d6d944` harness creep: reported text neutron 0.0979 and
balanced 0.1064–0.1066 were dict-assisted, not core coding.

**Fix**: defaults reverted (`auto_dict: false`, CLI `--dict none`). Bench `None` rows are
true no-dict again; `--dict auto` remains opt-in for the C10 track.

**Honest re-measure** (level 0, no-dict, this binary):
- text fast 0.1205 (216,985), balanced 0.1112 (200,145), neutron 0.1034 (186,217).
- C3 RED (best 0.1034 > 0.0982, balanced 0.1112 > 0.1075). C5-text RED.
- C10 still GREEN (opt-in auto balanced 0.1064 vs no-dict 0.1112 = −4.3%).
- Repetitive/incompressible unchanged (auto-selects none there).
- 166 lib + 13 golden green.

**Lesson**: all post-`2d6d944` ratio deltas must be re-read as dict-assisted; the core
coding task (v8–v15 adaptive work) still stands on its no-dict merits below.

---

## 2026-10-11: mixed-order adaptive literals, chunk v14 — KEPT (C3 MET)

**Built**: `MixedLitModel` — blends the class-based and exact-previous-byte adaptive models
**per bit** (linear average, both updated), including the matched-literal nodes. `rc` gains
raw-probability `encode_bit_raw`/`decode_bit_raw`. Trialed against every other literal
coder; mode bit 6 selects it. v14.

**Measured** (bench, level 0, payload bytes):
- text: fast 214,317 (unchanged), balanced 192,264→**191,953 (0.1068→0.1066)**,
  neutron 177,087→**176,217 (0.0984→0.0979)**.
- repetitive unchanged (1,576 / 1,666 / 1,312); incompressible unchanged.
- 512 KiB text fixture: v13 60,983 → v14 **60,173 (−1.3%)**. 165 lib + 13 golden green.

**Criteria**: **C3 ✅** — best mode **0.0979 ≤ 0.0982** *and* balanced **0.1066 ≤ 0.1075**.
**Session text: 0.1126 → 0.0979 (−13.1% relative)**, past zstd/19. C5 (xz 0.0949) is ~3%
further.

---

## 2026-10-11: richer adaptive literal context, chunk v13 — KEPT (text fast −4.4%)

**Built**: an alternative adaptive literal context — **exact previous byte + flag** (512
contexts) instead of the class-based `lit_ctx`. The encoder trials both adaptive contexts
(and rANS/Huffman) and sets mode bit 5 when the exact one wins, so it can never regress
(repetitive keeps the class context). v13 supersedes v12 for adaptive-literal chunks;
v10–v12 still decode on the class context.

**Measured** (bench, level 0, payload bytes):
- text: fast 224,199→**214,317 (−4.4%)**, balanced 195,761→**192,264 (0.1087→0.1068)**,
  neutron 178,139→**177,087 (0.0989→0.0984)**.
- repetitive: unchanged (1,576 / 1,666 / 1,312) — class context retained.
- incompressible unchanged; 164 lib + 12 golden green both profiles; deterministic.
- 512 KiB text fixture: balanced **v13 exact context**, 60,983 B.

**Criteria**: **C3 balanced ✅ 0.1068 ≤ 0.1075**, best mode 0.0984 vs 0.0982 (0.2% short).
**Session text: 0.1126 → 0.0984 (−12.6% relative)**.

---

## 2026-10-11: adaptive length + offset streams, chunk v12 — KEPT (text −2.3..−2.8%)

**Built**: the length (`len`+`rep`) and offset streams are now trial-coded with the
adaptive range coder too (`BitTreeModel`: 7-bit tree for length codes, 8-bit × 7 contexts
for offset codes), with **no tables** transmitted. Chunk v12 (modes byte bits 3/4).
Wire order kept `flag, lit, len, off, rep, bits`. v12 golden.

**Measured** (bench, level 0, payload bytes):
- text: fast 227,747→**224,199**, balanced 200,397→**195,761 (0.1113→0.1087)**,
  neutron 183,221→**178,139 (0.1018→0.0989)**.
- repetitive: fast 2,077→**1,576 (−24%)**, balanced 1,920→**1,666 (−13%)**,
  neutron 1,400→1,312.
- incompressible unchanged; 164 lib + 11 golden green both profiles; deterministic.
- 256 KiB text fixture: v11 46,860 → v12 **45,613 (−2.7%)**.

**Session text: 0.1126 → 0.0989 (−12.1% relative)**; **C3 best-mode gap now ~0.7%**
(0.0989 vs 0.0982), balanced 0.1087 vs 0.1075.

---

## 2026-10-11: matched-literal context, chunk v11 (LZMA-style) — KEPT (small text, rep −4%)

**Built**: the adaptive literal coder now uses the LZMA **matched-literal** context: when a
literal follows a match, the byte that match predicts is used to bias the bit tree
(`0x300` nodes/context: plain + match-bit-0 + match-bit-1). Applies after *any* match
(the rep state is replicated in the encoder so both sides agree). v11 (v10 = adaptive
without matched, kept for the pushed v10 golden).

**Measured** (bench, level 0, payload bytes):
- text: fast 228,918→227,747, balanced 201,280→**200,397**, neutron 183,978→**183,221
  (0.1022→0.1018)**.
- repetitive: balanced 2,006→**1,920 (−4.3%)** (rep matches feed matched literals);
  fast/neutron unchanged.
- incompressible unchanged; 164 lib + 10 golden green both profiles.
- **Session text: 0.1126 → 0.1018 (−9.6% relative)**; C3 gap ~3.7%.

---

## 2026-10-11: adaptive binary literal coder, chunk v10 (LZMA-style) — KEPT (text −1.7%)

**Built**: `entropy::rc` — a binary range coder (LZMA constants: 11-bit models, move-bits 5,
top 1<<24) plus a `LitModel` (8-bit bit-tree, adaptive, one 256-node tree per lit context).
The literal stream is now trial-coded three ways — static rANS, per-context Huffman, and
**adaptive range coding with no transmitted tables** — and the smallest wins. Chunk v10
(modes byte bit2). 2 range-coder unit tests + v10 golden (`fixture_text256k.bin`).

**Measured** (bench, level 0, payload bytes):
- text: fast 233,163→**228,918**, balanced 204,664→**201,280 (0.1137→0.1118)**,
  neutron 186,779→**183,978 (0.1037→0.1022)**.
- repetitive: fast 2,161→2,077, balanced 2,073→2,006, neutron 1,492→1,400.
- incompressible: unchanged. Deterministic; 163 lib + 10 golden green both profiles.
- 256 KiB text fixture: v9 49,112 → v10 **46,860 (−4.6%)**.

**Note**: with adaptive coding there is no table cost, so richer literal contexts are
"free" — but 6-bit contexts measured *worse* (slower adaptation per sparse context), so
order-1 (4 bits) remains the pick. **Session text: 0.1126 → 0.1022 (−9.2% relative)**;
C3 gap now ~4.1%.

---

## 2026-10-11: dictionary + table + bucket saturation (text modelling) — analysis

**Dictionaries (option 1)**: retrained on `_dictsrc/text` at 128 KiB (matches id 4:
0.1137), 256 KiB (0.1133, −0.35%), min_docs 1 (0.1137). **Plateau** — the auto-dict's
−4.9% was the bulk of the dictionary value; a bigger/better n-gram dict adds ~0.35%.
The match window (8 MiB balanced) already reaches the whole dict, so size is not the limit.

**Table compression**: total table overhead is 2.04% (lit Huffman tables 2,402 B, rest
~1,640 B). Order-2 literals are a net loss **on the streams alone** (+961 B) before tables,
so compressing tables cannot make richer static contexts win. Available gain < 1%.

**Bucket floors** (neutron text, 186,644 B payload): flag 8.9% (now order-1), lit 28.6%,
len 13.1%, rep 1.8%, off 19.0%, bits 26.4%. Probes: offset code flat (6.65 bits), offset-low
nibbles **3.9997/4.0** (uniform), literal contexts optimal at order-1. Every *static-tuned*
lever is exhausted.

**Conclusion for C3/C5**: the remaining ~5.6% is the **literal stream (28.6%, 5.06
bits/literal)**. A static per-chunk model cannot beat ~5 bits here; closing the gap needs an
**adaptive context model** (LZMA-style binary literal coder: bit-by-bit, context-indexed
adaptive probabilities). That is a new coder + wire change — the next big build.

---

## 2026-10-11: text modelling floors (probes) — analysis

Session-start learning, then probes that bound what is left:

- **Literal contexts are optimal at order-1** (neutron `lit_ctx_bits=4`): order-2 (5) and
  order-3 (6) both *larger* (lit stream 53,333 → 54,098, plus more tables). More context
  splits the sample per Huffman table and loses.
- **Offset-code context is spent**: entropy 6.6504 (flat) → 6.6407 (current previous-offset
  bit-length) → 6.6090 (length-class) bits/sym. A richer context would save ~0.04 bits,
  ~0.1% — not worth the tables.
- **Flag order-1 helps**: 1.214 → 1.006 bits/sym (shipped, +1.8% text, +11–20% rep).

Remaining neutron-text payload buckets: lit 28%, **bits 26% (raw)**, off 18.6%, len 12.8%,
flag 10.5% (now order-1). The `bits` stream is mostly the 4 uniform offset-low nibbles
(irreducible) plus near-uniform slot extra bits. So text ratio (~0.1037) is near this
architecture's floor; further gains need a different model (mixed contexts with compressed
tables, or structural transforms), not more tuning of the existing streams.

**Session text progress**: neutron 0.1126 → **0.1037** (−7.9% relative) via Huffman
literals + auto-dictionary + order-1 flags.

---

## 2026-10-11: order-1 flag context, chunk v9 (modelling) — KEPT (text −1.8%, rep −11..−20%)

**Built**: the flag stream (one symbol per sequence, order-0) is now trial-coded under an
**order-1** context — one model per previous flag. Pure coding win: the sequence list is
unchanged, only the flag bits shrink. Probe measured order-0 1.214 → order-1 **1.006
bits/sym** on text. Chunk v9 (modes byte: bit0 lit-Huffman, bit1 order-1 flags); order-0
remains the incumbent so a chunk can never grow. v9 golden (`fixture_text256k.bin`).

**Measured** (bench, level 0, payload bytes):
- text: fast 237,494→**233,163**, balanced 208,191→**204,664 (0.1156→0.1137)**,
  neutron 190,182→**186,779 (0.1056→0.1037)**.
- repetitive: fast 2,695→**2,161 (−20%)**, balanced 2,073, neutron 1,678→**1,492 (−11%)**
  (flags cluster heavily on repetitive data).
- incompressible: unchanged. Deterministic; 161 lib + 9 golden green both profiles.

**Progress on C3**: text best mode now **0.1037** vs target 0.0982 — gap shrank from ~7.5%
to **~5.6%** relative.

---

## 2026-10-11: content-aware auto-dictionary by default (idea #41) — KEPT (text −5%)

**Built**: `CompressOptions.auto_dict` defaults **on**. When no dictionary is supplied the
engine now trial-selects the best built-in for the input (`select_dict`), instead of
requiring `--dict auto`. Guaranteed non-regressing (no-dict is the incumbent). The trial
prefix is 8 KiB and the trial short-circuits when the no-dict prefix is incompressible
(so random/already-compressed data pays ~one prefix compress, not five). CLI default
`--dict auto`; `--dict none` opts out.

**Measured** (bench, level 0, `.vdx` payload bytes):
- text: fast 242,089→**237,494**, balanced 218,964→**208,191 (0.1216→0.1156, −4.9%)**,
  neutron 201,665→**190,182 (0.1120→0.1056, −5.7%)**. Picks id 4 (rust).
- repetitive: unchanged (2,695 / 2,073 / 1,678) — correctly keeps no-dict.
- incompressible: unchanged (200,121 / 200,123 / 200,125).
- CLI compress on text: no-dict ~49.5 ms → auto ~42 ms — **faster as well** (the dict
  improves matches and cuts literal/parse work, more than paying for the trial).
- Deterministic (byte-identical across runs); 161 lib + 8 golden green both profiles.

**Impact**: this is the first real content-aware (per-file) engine step, and it moves C3/C5
closer (text balanced 0.1156, neutron 0.1056 vs xz −9e 0.0949).

---

## 2026-10-11: content-aware compression survey (SET groundwork)

**Tool**: `examples/filter_trial.rs` — trials every candidate filter (none/delta/transpose)
on a file and prints the resulting chunk size, and a case-fold experiment.

**Measured on `corpus/text/all.bin`** (balanced, 1.80 MB):
- `None` = 218,815 (0.1215) — **best by far**.
- Delta(1/2/4/8/12/16): 269k–539k (all far worse).
- Transpose: does not fire (no uniform line structure).
- **Case-fold** (lowercase A-Z + packed case bits appended): **251,349 (+15%)** — the
  lowercase merge does not recover the case-stream cost and breaks case-sensitive matches.

**Note**: automatic dictionary selection already exists (`parallel::select_dict`, idea #41:
trial-compresses a prefix against each built-in dict, no-dict as incumbent). So the
"content-aware engine" already has its dictionary axis.

**Conclusion**: on the pinned text corpus *no existing transform helps* — the C3/C5 gap is
modelling (offsets 41%, literals 33% of output), not transform selection. A per-file
selector has real product value for structured/heterogeneous data but will not by itself
close the xz gap. Recorded so future work targets modelling, not selection, for C3/C5.

---

## 2026-10-11: 64-bit rANS coder (Phase 2) — BUILT, NOT WIRED (latency-bound)

**Built**: `entropy::rans64` — a 64-bit-state rANS with **16-bit renorm units** (state in
`[2^31, 2^47)`, so renorm fires ~every 4 symbols instead of ~every 1). Same model, same
arithmetic, coded size identical within bytes; 4 round-trip tests, extensive property
data. `entropy_bench` gains an `rANS64` row.

**Measured (micro, same process)**: rANS **4.10 ns/symbol**, rANS64 **4.01 ns/symbol** —
~2%, *not* the 3–4× a branch-bounded model predicted.

**Finding**: single-stream rANS decode is **latency-bound**, not branch-bound. The critical
path is `state → slot → sym → freq/start → state`; widening the state does not shorten it.
This also explains why Huffman is faster (shorter dependency chain), and why the earlier
table-packing and unchecked-loop experiments were neutral. **The 64-bit coder is kept as
infrastructure but not wired** (it would change the wire for no ratio-neutral gain).

**Real decode is ~17.5 ns/symbol total** (6.8 ms / 388k symbols) while the coder is ~4 ns —
so ~13 ns/symbol is loop overhead (Result, branches, Vec push, context, match copy), and
*that* is the target for 1 GB/s, not the coder.

---

## 2026-10-11: multi-symbol Huffman flag decode (Phase 2, step 1) — REVERTED (ratio)

**Built**: `HuffmanDual` — a `u16`/`u32` table that decodes **up to two symbols per
lookup** (built from a `HuffmanCodec`), plus offline `entropy_bench` numbers. Flag stream
Huffman-coded behind a v9 modes byte with the dual decoder; literal stream unchanged.

**Measured (micro)**: dual Huffman **2.10 ns/symbol**, single Huffman 2.53, rANS 5.07 —
~2.4× faster than rANS.

**Measured (full decode, best-of-3, same session)**: text best **7.2 ms → 6.6 ms (−8%)**.
Real speed win.

**Why reverted**: Huffman's integer-bit codes lose badly to rANS's fractional bits on a
*skewed* flag distribution. Full-bench ratio: text balanced 218,964 → 224,925 (**+2.7%**),
neutron 201,665 → 206,174 (+2.2%); repetitive balanced 2,073 → **3,124 (+51%)**, neutron
1,678 → 2,579. That breaks C2/C3 outright, so the coder switch is not viable as-is.

**Kept**: the multi-symbol decoder (tested, `dual_decoder_round_trips`) as future
infrastructure, a `HuffmanDual` row in `entropy_bench`, and a neutral flag decode+count
fusion (one traversal instead of two).

**Conclusion**: decode speed must come from **match copy (wildcopy), unchecked inner
loops, and fewer branches**, not from switching the sequence coder — rANS's ratio is
load-bearing on skewed data.

---

## 2026-10-11: decode-throughput harness + entropy micro-benchmark (Phase 2 diagnosis)

**Built** (tooling, no wire change): `examples/decode_bench.rs` (warm, in-process decode of
one chunk payload, median over N iters — removes CLI/container/IO noise), `examples/
entropy_bench.rs` (rANS vs Huffman single-symbol decode), and a buffered 64-bit
`BitReader` (was re-assembling bytes from scratch on every `get`).

**Measured**:
- text warm decode **6.8 ms = 252 MB/s** (the CLI's 8.9 ms includes ~2 ms container +
  checksum + allocation). repetitive *no-dict* decode **3.4 ms = 794 MB/s**.
- allocation is 0.01 ms — not a factor.
- **Huffman decode is 1.85× faster than rANS per symbol** (2.18 vs 4.04 ns, +2% bytes).
- decode split: pass 1 (flags, 171k) ≈ 1.8 ms, pass 2 (expand) ≈ 4.5 ms. ~388k entropy
  symbols total at ~17 ns each including loop overhead — i.e. the coder is ~25% of the
  cost; the rest is branches, bounds checks, `Result`, `Vec` push and per-symbol context.

**Tried and reverted** (all measured *slower*, harness): tracked previous bytes to skip
per-literal tail reads (+0.3 ms), fused flag-decode single pass (+5 ms), concrete
non-`Option` decoders (+0.7 ms), lane-striped flags (+1 ms). The existing two-pass loop
is already well-tuned by LLVM; hand-restructuring loses.

**Conclusion**: reaching 800 MB/s–1 GB/s needs an architectural rewrite — multi-symbol
Huffman tables for the sequence streams, wildcopy, and combined/interleaved sequence
coding — not further micro-optimization. The harness is committed so that work can be
measured honestly.

---

## 2026-10-11: manual match copy in decode (Phase 2) — KEPT (−20% repetitive decode)

**Built**: replaced `Vec::extend_from_within` in `copy_match` with one `reserve` + raw
pointer copy (`copy_nonoverlapping` for non-overlapping matches, a byte loop for
self-overlapping ones), each `unsafe` block carrying a SAFETY note. Also hoisted the
loop-invariant expansion bound out of the per-sequence check.

**Measured** (CLI decode, median of 5): repetitive balanced **20.7 ms → 16.5 ms (−20%)**,
text balanced ~9.3 ms unchanged. 156 lib + 8 golden green both profiles; bytes identical.

**Tried and rejected** (measured): concrete non-`Option` stream decoders (decode
*slower*, ~+0.7 ms), 4-way lane-striped flag rANS (slower, +19 B), flag/offset Huffman
(slower decode, +encode). The text path is per-symbol entropy-decode bound and resists
these micro-optimizations.

---

## 2026-10-11: Huffman build: arena tree + dynamic packed fast table (idea 86) — KEPT

**Built**: replaced the Box-allocating Huffman tree with an index arena and a fixed
`FAST_BITS` table with a per-codec packed `u16` table of width `min(max_len, 12)`, so
all-but-pathological codes resolve in one lookup. Added `huffman_stream_len` (exact
byte estimate, unblocks size-based trials without a second encode). Also reverted an
experimental flag/offset Huffman trial: it was measured to *slow* decode (Huffman is
not faster than this rANS decoder) and cost encode time for ~0.1% ratio.

**Measured** (bench, level 0): text fast 242,678→242,089 (−589 B); balanced 218,964 /
0.1216, neutron 201,665 / 0.1120 (unchanged); repetitive 2,695 / 2,073 / 1,678
(unchanged); 156 lib + 8 golden green both profiles.

**Finding**: Huffman literals are a **ratio** tool here, not a decode tool — the rANS
decoder is already division-free and one-lookup. Decode on text is per-sequence bound
(~50 ns/sequence, 171k sequences/chunk), so C8 needs Phase 2 (interleaved/SIMD decode),
not more Huffman.

---

## 2026-10-11: Huffman literals, chunk v8 (idea 86) — KEPT (ratio win, decode neutral)

**Built**: `entropy::huffman` — canonical LSB-first codes, zlib length-limit repair with a
validated balanced fallback, an 11-bit fast decode table and a 64-bit refill reader. The
encoder builds the literal stream *both* ways (rANS models and per-context Huffman tables)
and writes v8 only when the Huffman stream + tables is strictly smaller, so a chunk can
never grow. The decoder dispatches on the version byte: v≤7 reads rANS literal models, v8
rebuilds per-context codecs from the serialized code lengths. New golden
`v8balanced_rep.vdx`; 156 lib + 8 golden green both profiles.

**Measured** (bench, level 0, medians):
- text: fast 242,678 (unchanged), balanced 219,682→218,964 (−0.33%),
  neutron 202,706→201,665 (−0.5%).
- repetitive: fast 2,715→2,695, balanced 2,386→2,073 (−13%), neutron 2,562→1,678 (−34%).
- incompressible: unchanged (200,121/200,123/200,125).
- decode (text, balanced): ~205 MB/s → ~207 MB/s — **neutral**. Literal decode is not the
  dominant cost; the flag stream is one rANS symbol per sequence (171k/chunk).

**Analysis**: Huffman literals are a genuine ratio win on text and repetitive (sparse
contexts beat rANS-with-uniform-prior) and are ratio-safe by construction. They do **not**
move C8 because flags, not literals, dominate decode. Next C8 lever: Huffman the flag
stream (small alphabet, highest symbol count).

---

## 2026-10-11: v7 direct-long length ladder (idea 87) — KEPT

**Built**: chunk v7 extends direct length codes to 227..273 (codes 70..116,
exact cover, no overshoot); v3 ladder frozen for ≤v6 decode (v1-style
dual-path); Hist/Models/pricers ride the resized alphabet automatically
(sparse wire tables keep unused codes ~free); v7 golden pair
(`fixture_rep.bin` + `v7balanced_rep.vdx`, 109 capped-273 matches proven in
the payload before anchoring).

**Measured**: rep fast 10,473→2,715 (−74%), balanced 10,146→2,386 (−76%),
neutron 10,076→2,562 (−75%); text fast −1,720, balanced −1,785, neutron
−1,502 (≈−0.8% each, matching the probe's ~1.6 KB); incomp identical.
Neutron rep time 5–8 s → 8.8 s (bigger tables; no criterion, noted).
149+7 green both profiles.

---

## 2026-10-11: transpose padded-cache (idea 84 follow-up) — KEPT (−25% rep time)

**Built**: `Filter::Transpose` carries the gate-materialized padded buffer
(`Arc<Vec<u8>>`; header still width/stride/head only, decoder rebuilds from
columns) so `apply` reuses it instead of padding twice. Design B semantics:
the WHOLE input is padded (head region too), head splits padded coordinates
on both sides, undo rejoins before unpadding — marker fields can never
straddle the split. `Copy` removed from `Filter`/`ParseParams`; moves are
pointer-sized via the `Arc`.

**Measured** (worktree A/B vs HEAD, interleaved engine ms, timestamp-verified
fresh binaries): fast rep 38.7/49.1/42.5/41.9 → 34.3/32.4/30.9/30.5;
balanced rep 44.0/42.3/41.9 → 32.0/30.9/32.4 — consistent **−20–25%** on
transpose paths. Bytes byte-identical everywhere (cache is provably the same
content: padding is pure). 148+6 green both profiles. C6-rep moves right
(2.50×→~2.1× est.), still red; C7 unaffected (text never transposes).

---

## 2026-10-11: idea 87 extra-bits probe — GO (v7 ladder extension queued)

**Probe**: temporary env-gated per-category histograms in `collect_*`
(text/neutron, one chunk; probe removed after measurement):
A off-low 165,600b→165,587b gap 13b (~0%, EXCLUDE as predicted);
B off-slot 196,514b→172,619b gap 23,895b (12.2%, diffuse — top-8 codes hold
31%, needs ~20 tables, marginal);
C len-slot 26,479b→13,087b gap 13,392b (50.6%), of which rep×code-70 alone is
11,851b (88%) and new×code-70 another 983b.
Balanced text: B 26,763b (12.0%) + C 16,081b (62.4%, rep70 13,979b). Rep:
C-rep70 62,266b gap (99.8%!) — capped-273 matches pile on one extra value.

**Go/no-go** (idea's own rule — net ≥ 0.5% AND ≥10% below): PASS (~2.3% on
text, C at 50%+ below). Design: v7 ladder extends direct codes to 227..273
(codes 70..116), freezing the v3 ladder for ≤v6 decode (v3 precedent, not new
streams — no new tables count, pricers automatic, decode threading
unchanged). B-category (diffuse off-slot extras) stays raw, documented.

---

## 2026-10-11: tracker hygiene — #2/#16/#61 WONT, #86 opened (no code change)

**#2 SIMD rANS**: unbuildable under §3.4 (stable-only, no `std::simd`) — WONT
by binding invariant, not measurement. Scalar path is division-free
table-driven rANS anyway (read the loop: AND + loads + mult; Barrett
premise dead on arrival — checked before building anything).
**#16 BtFinder**: unbuildable under §3.5 (removed as O(n²), never-re-add
rule) — WONT by invariant.
**#61 sharded finder**: windows already ARE the deterministic sharding;
cross-thread table sharing breaks determinism; sharable redundancy ~10%;
micro-slices measured dead (skip: +5% AND slower; 2nd hash: ~2× slower).
WONT with the full argument.
**#86 opened**: Huffman literals (v7) as the documented C8 path.
148+6 green, tree otherwise untouched.

---

## 2026-10-11: default-auto verdict — stays opt-in (no harness change)

**Measured**: auto-trial costs ~+1 ms on balanced text (prefix trials are
cheap next to the 1.8 MB main compress) — NOT the blocker feared. Auto picks
id 4 on text (210,585), none on rep (structurally regression-free).

**Verdict**: default stays `none`; pinned bench stays no-dict. Rationale: the
bench harness pins `dict:none` explicitly (`CompressOptions::new` + opt-in
`--dicts` rows), so a CLI-default flip would not move §2 numbers anyway — and
redefining "best mode" to include auto-dict rows would be harness creep
(anti-gaming: zstd rows are no-dict too). Dict work lives on the C10 track
(green at 4.9%). Also fixed the `load_dict` error string missing `rust`.

**C3/C5-text state of play**: no shippable lever remains in the tracker for
pinned no-dict text numbers (parse exact-enough ×4 probes, prices exact,
discovery sufficient, contexts table-blocked, E10 WONT, LDM/BCJ/stride content
mismatch, block-split cold-loss dominated). Needs a breakthrough-scale
representation idea or a v7 wire feature (e.g. Huffman literals for C8).

---

## 2026-10-11: PGO release builds adopted (idea 65) — C7 GREEN

**Built**: `scripts/pgo.ps1` (instrument → train every corpus × mode + decode
→ per-file merge → optimized build) + committed `pgo/merged.profdata`
(2.7 MB, 17 profiles). `Cargo.toml` untouched — PGO is RUSTFLAGS-driven so
default builds stay reproducible; the script + profile make the optimized
binary reproducible on any machine with `llvm-tools-preview`. Two script bugs
fixed along the way (PowerShell `$ErrorActionPreference` vs cargo chatter;
`LLVM_PROFILE_FILE` per-PID — without it 16 training runs overwrite one
`default.profraw` and only the last survives).

**Measured** (5-run medians; bytes byte-identical everywhere — PGO never
changes semantics; 148+6 green):

| cell | plain median | PGO median | ratio |
|---|---|---|---|
| fast text / zstd/3 | 25.12 / 12.99 = 1.93× | 22.38 / 14.72 = 1.52× | C6-text safer |
| fast rep / zstd/3 | 30.33 / 11.48 = 2.64× | 32.74 / 13.12 = 2.50× | still red, better |
| balanced text / zstd/3 | 35.87 / 12.99 = 2.76× | 33.24 / 14.72 = **2.26×** | **C7 GREEN** (≤2.5×) |

C7 flips green with headroom (2.26 vs 2.50 bar). C6-rep improves 2.64→2.50
but stays red. Neutron ~15% faster too (no criterion, faster iteration).

---

## 2026-10-11: pad-then-transpose v6 filter (ideas 84+85) — C4 AND C5-rep GREEN

**Built**: `Filter::Transpose{width,stride,head}` (chunk tag 3, v6):
numbers-pad, then matrix-transpose uniform `\n` rows; head passthrough +
derivable tail; strict fallible undo; transpose-first gate with numbers
fallback. Plus `repair_window_reps`: S1 windows' local rep tokens rewritten
as explicit on global mismatch (the transpose exposed silent corruption
≥512 KB windowed-only — slot-0-convergence luck breaking on periodic
columns; serial always worked).

**Measured**: rep balanced 29,859→**10,146** (0.0036), fast 31,377→10,473,
neutron 32,418→10,076 — best ratio on repetitive, ~2× better than xz −6
(0.0077). Text/incomp byte-identical (gate declines). 148+6 green both
profiles (new `windowed_parse_replays_through_global_rep_state` test +
v6 golden pair). C4 ✅ (≤0.0094 all modes), C5-rep ✅ (≤0.0077).

---

## 2026-10-10: matrix-transpose prize probe — 3.25× on rep (v6 build queued)

**Probe** (offline, no code change): rep corpus lines are 57/56/55/54/53 B;
full 57 B lines (45K of ~50K, 2.565 MB) transposed column-major: 47/57
columns have ≤2 distinct bytes. Compressed with stock balanced-L0:
**9,177 B** vs current 29,859 — 3.25× smaller. Extrapolated full-file
~9–12 KB beats zstd/19 (26,700) and nears xz (21,988).

**Design emerging**: Numbers-pad first (equalizes line lengths AND marks
fields at fixed strides), then matrix-transpose; undo is transpose-back +
numbers-undo. Markers land in constant columns, harmless. Needs chunk v6
(tag 4: W + Ll), stride gate (dominant \n-gap share), strict undo, golden.
Queued as the C4 build — first lever with headroom past zstd/19 on rep.

---

## 2026-10-10: chain3-at-L0 probe — identical bytes, pure cost (gate correct)

**Probe**: temporary `chain3: true` at balanced L0 (was `level >= 3`).

**Measured**: rep 29,859 and text 221,467 byte-identical; only slower. Reverted.

**Attribution**: the L3-on-rep −852 B (29,859→29,007) belongs to the lazier
lookahead (`lazy_ahead/min_gain` 2 at ≥3, idea 29's measured gate) and/or
depth 17 — not chain3. The ≥3 gate for all three stays correct.

**C4 diagnosis update**: balanced-rep's 49K literals are mostly varying digits
(counters differ per line in the last digit); padded alignment already captures
everything matchable, and shorter takes / deeper search / optimal parse all
lose or draw. The untried direction is a digit-COLUMN transpose (column-major
numbers: high-order columns are near-constant across lines) — a new filter,
i.e. chunk v6 + golden. Queued as the C4 build.

---

## 2026-10-10: optimal-DP contraindicated on periodic data (no code change)

**Measured**: balanced rep L9 (optimal DP) = 31,101 vs L0 (lazy) = 29,859
(+1,242 B worse). L9 takes 63,766 matches with 11,302 literals; its
rep-length stream costs 8,249 B vs L0's 1,119 B — the same model-spread
disease as neutron-rep (idea 83 family): exact pricing against spread models
systematically overvalues far/short takes, and the rep table pays for the
diversity.

**Verdict**: better parsing will not fix C4 — the gap is models/pricing, not
decisions. Extends the level-≤3-for-periodic rule: optimal parsing is
contraindicated on periodic data at ANY level. The remaining C4 lever is the
rep-length table externality (penalize novel rep lengths in DP pricing).

---

## 2026-10-10: #17 triage + min_match probe + windowed-rep test (no behavior change)

**#17 hybrid triage (no build)**: lazy+DP-per-hard-window sits strictly between
lazy and full-optimal on both axes, and full-optimal balanced (204,480) still
misses C3's balanced clause (≤193,553) — a hybrid flips nothing while deepening
red C7. Not built. Side finding that unblocks future splices: windowed parses
replay cleanly through ONE global rep state (proven by new test below), via
slot-0 convergence (every explicit New sets slot 0 in both local and global
state) plus in-window depth for deeper slots.

**min_match 4→3 probe (balanced)**: rep 29,859→29,936 (+77 B), text
221,467→221,388 (−79 B) — noise both ways, speed worse. Reverted. Len-3
rep/LDM takes dilute the rep table for no gain (E8-bimodal family); min_match
4 stays.

**Test added**: `windowed_parse_replays_through_global_rep_state` (threads 0
and 8 on rep-heavy input, asserts Rep1+ traffic exists and global replay is
byte-exact). The suite previously replayed serial parses only. 139+5 green.

---

## 2026-10-10: idea 50 closed fully — stream-split collapses (no build)

**Argument**: the as-written variant (separate word/separator streams+models)
has no third mechanism. Splitting literals by CURRENT-byte class is unknowable
to the decoder before it decodes the byte — recovering it needs ~1 selector
bit per literal (~13 KB on text, kills the idea). Splitting by PREV-byte
class is exactly the order-1 class partition idea 81 shipped (chunk v4).
Token-substitution already measured and reverted (+8–13%). No build; WONT.

---

## 2026-10-10: weak-hash paradox — REVERTED (−2% ratio, −20% speed)

**Probe**: single-multiply hash fold instead of splitmix64 finaliser in
`MatchFinder::hash` (1 mult vs 2, theory: cheaper inserts).

**Measured** (deterministic, corroborated ×2, harness-verified round-trips):
fast text 244,398→239,419 (−2.0%), balanced text 221,467→217,140 (−2.0%),
fast rep −1.4%, balanced rep flat, neutron byte-identical (MultiHash
untouched). Speed TANKED: fast rep 30→34 ms, balanced text 32→45 ms.
Reverted per §4 (speed criteria already red; −20% time for −2% bytes is the
wrong trade while C6/C7 bleed).

**Mechanism (the valuable part)**: the weak hash keys effectively on ~2–3
prefix bytes (low-bit triangularity), so buckets pile up and depth-capped
walks examine MORE candidates every position — accidental search widening.
Denser chains = wider search = better matches + slower walks. The honest knob
for this trade is chain depth, not hash quality (never tune hashes to bench
numbers — collision pairings are corpus luck). Depth bumps now have a measured
motive, but they spend the same speed both modes can't afford; parked behind
C6/C7 structural work.

---

## 2026-10-10: ship built-in dict id 4 `rust` (#39) — auto picks it, C10 → 4.9%

**Built**: `DICT_RUST = 4` (`implode_rust.dict`, 128 KiB, trained on
`_dictsrc/text` with the fresh-majority gate) wired through `builtin()`,
`load()`, `builtins()`, `select_dict` trials, CLI `--dict rust`, and bench
`--dicts`. Pinned default bench byte-identical (default `--dict none`
unchanged); built-ins 1–3 bytes untouched (fingerprint-frozen).

**Measured**: text/balanced `--dict rust` → 210,588 round-trip verified
(−10.6 KB vs no-dict 221,467); `--dict auto` picks id 4 on text (C10:
4.9% ≥ 3%, was 2.4% via id 3), id 0 on repetitive (29,862, no regress);
bench `--dicts` text+dict4 = 210,585 best dict row. 138+5 green.

---

## 2026-10-10: trainer fresh-coverage gate (#39 sub-step) — KEPT (−2.5% dict)

**Built**: replace the binary covered-reject (ANY shared 8-gram drops the
candidate) with a majority-fresh gate (admit when ≥50% of 8-grams are new).
Short n-grams keep the exact-substring rule. Decoder/encoder untouched —
trainer output only.

**Measured**: retrained 128K dict on `_dictsrc/text` (513 docs): old 215,944
→ new 210,649 on text/balanced (−5,295 B, −2.5%; −10.6 KB vs no-dict).
Selections 13,472 → 6,307 (fewer, longer, higher-value). 138+5 green;
pinned no-dict bytes byte-identical (trainer not on the compress path).
Rep forced-dict +233 B (auto-select would reject; C10 no-regress structural).

**Not yet shipment**: CLI custom-id dicts can't verify/decode by id
(pre-existing: `--id 0` default collides with NO_DICT; unknown ids unloadable
at decompress). Better dicts ship as NEW built-in ids — follow-up plumbing.

---

## 2026-10-10: #39 tf-scoring trainer variant — REVERTED (burst overfit)

**Built**: rank trainer candidates by total occurrences × (len − cost) instead
of documents × (len − cost), keeping `min_docs` as gate (segment-growth
accounting per the code's own TODO). Same pool/coverage machinery.

**Measured**: retrained 128K dict on `_dictsrc/text` (513 docs): old-df dict
→ 215,944 on text/balanced, new-tf dict → 217,477 (+1,533 B, +0.7%).
Reverted per §4.

**Why**: total occurrences overfits to bursty n-grams (1000× in 2 files
outranks broadly-useful patterns) that don't generalize to unseen text;
document frequency was already the better generalization signal. Inverts the
code comment's hypothesis. Lesson for a real suffix-array COVER: it must
discount burst concentration too, not just count covered bytes. Shipped
built-ins (ids 1–3) untouched regardless — their bytes are load-bearing
(fingerprint-gated back-compat), so better dicts ship as NEW ids.

---

## 2026-10-10: dictionary ceiling probe — up to −63 KB on text (no code change)

**Probe**: crafted VDXD files with payload = the text corpus's own prefix
(perfect-content dictionaries; custom Python xxh64 verified vector-equal to
`checksum::xxh64` on 5 inputs first), compressed with `--dict <path>`:
balanced+128K → 191,003 (0.1061, −30 KB/−13.6%); balanced+512K → 158,144
(0.0878, −63 KB/−28.5%, beats xz −9e 0.0949); neutron+128K → 175,546
(0.0975, beats zstd/19 0.0982); fast+128K → 212,048 (0.1178, beats zstd/3).

**Today's auto-select for comparison**: text/balanced picks id 3 → 215,836
(−5.4 KB, C10-grade); rep correctly picks none. Built-in quality captures
<20% of the ceiling — the gap is dictionary CONTENT (#39), not selection.

**Implication**: dictionary work is the highest-EV representation lever left
(C3/C5 reachable via neutron+128K-quality and balanced+512K-quality dicts).
Open product question (not decided): whether `--dict auto` becomes the
default so the pinned bench reflects real-world behavior — trials cost speed
(C6/C7 already red), so it needs a cheaper trial or it trades red criteria.

---

## 2026-10-10: idea 15 suffix-array prize probe — WONT (hundreds of bytes)

**Probe**: brute-force exact-longest vs finder best_match at every 97th position
(64 KB slices, temporary integration test, deleted after): single-table chain
11,902 vs exact 15,519 B (rep), 15,436 vs 17,808 B (text); neutron's real
MultiHash finder 11,280 / 15,253 — multi-salt recovers ~nothing beyond single.

**Why dead**: longer matches code sublinearly (length-code delta ~1–2 bits per
extension), sampled extensions overlap (can't be summed), and the honest
end-to-end ceiling is hundreds of bytes — 1–2 orders below C3 (27 KB) and C4
(3.2 KB). Discovery is not the binding constraint; coding (lit/bits/off) is.
Same verdict class as #23/#24/#26/#32: the parse side is exact-enough.

---

## 2026-10-10: idea 14 short-key rescue + idea-33 pricing — REVERTED (dead combo)

**Built**: head-only 4B table in `MatchFinder` (+128 KiB), rescue probe firing
only on 8B miss, takes through idea-33 pricing. Mechanism unit-proven
(`rescue_table_links_what_8b_keys_miss`). This combination (M2 discovery +
idea-33 takes) was never measured — M2 predates idea 33.

**Measured**: rep all-modes byte-identical (no profitable shorts among
8B-misses on periodic data); text fast/neutron identical, balanced
221,193→221,510 (+317 B); speed TANKED (fast rep 30→60 ms, fast text 25→38 ms,
balanced 32→42 ms). Reverted per §4.

**Why**: profitable shorts among 8B-misses are ~zero — the few takes idea 33
approves still lose end-to-end (model-shift second order). And the per-insert
second hash ~doubled parse time: inserts are hotter than assumed (3 stores +
2 hashes × 3M positions). Lesson for #61: table-maintenance cost dominates;
sharding must cut per-insert work, not just parallelize it.

---

## 2026-10-10: skip covered inserts (fast-only) — REVERTED (+5% text, slower)

**Probe**: `skip_covered` in `ParseParams` (fast-only): skip `catch_up` hash
inserts for match-covered positions, zstd-lazySkipping analog. Tables are
hints, so round-trip safe by construction; expected −insert cost for some
missed in-span matches.

**Measured**: fast text 244,398→256,558 (+12,160 B, +5.0%), fast rep
31,377→32,053 (+676 B, +2.2%) — both far over the C2 line — AND rep got
*slower* (30→36 ms). Balanced/neutron byte-identical by design. Reverted.

**Why it backfired twice**: sparser tables find fewer matches; literals advance
1 B while matches skip dozens — so *fewer matches means more loop iterations*,
i.e. slower AND bigger. Speed comes from match coverage (byte-skipping), not
insert frugality. Same direction as the fast depth-1→2 note in the matcher
config. Insert cost was never the bottleneck; coverage is.

---

## 2026-10-10: idea 26 horizon probe — WONT (prize ±7 B)

**Probe**: temporary `DP_BLOCK = usize::MAX` (whole chunk one DP block —
strictly more optimal than any bidirectional pass could be): neutron rep
32,418→32,425 (+7 B), text 204,208→204,204 (−4 B). Both pure noise. Reverted.

**Why**: the 1 MB restart loses nothing measurable — `dp_reps` carries across
the boundary, matches crossing one of 2–3 boundaries per file are rare, and
the DP re-syncs within bytes. Bidirectional machinery would chase ±7 B. Same
verdict class as #23/#24/#32 (exact-enough already).

---

## 2026-10-10: C6/C7 medians + fast-rep profile (no code change)

**Medians of 5** (`bench --corpus . --modes fast --modes balanced --level 0`):
fast text 25.12 vs zstd/3 12.99 = **1.93× ✅ C6-text GREEN**; fast rep
30.33 vs 10.93 = **2.64× ❌** (needs ≤21.9 ms, short −8 ms); balanced text
35.87 vs 12.99 = **2.76× ❌** (needs ≤32.5 ms, short −3.4 ms). Box variance
±20% run-to-run — medians only, never singles.

**Fast-rep parse profile** (2.9 MB filtered, 8 windows × 393 KB, 12 threads):
per span walk ~2.3 ms, consume ~2.7 ms, `other` (uninstrumented) ~4.3 ms;
101K iters ≈ 287 ns/iter. `catch_up` inserts ~every covered byte (~2.9M
inserts into a 32K-entry table). Numbers-filter expansion only +61 KB (+2%) —
not the driver. No single hot phase: needs structural work (#61 sharding,
#63 pipelining) or proper flamegraph profiling, not timer buckets.

**Decode spot**: balanced text 177–212 MB/s single-chunk (C8 still red).

**Ranked next**: #28 probes only touch DP paths (neutron/balanced-L≥4), NOT
L0 greedy/lazy — no C6/C7 effect at pinned levels. Speed levers that reach
L0: #61 sharded finder, #63 parse+encode pipelining, fast-mode insert
skipping (zstd-lazySkipping analog, ratio-risky vs +157 B C2 budget on rep).

---

## 2026-10-04: idea 30 per-level nice-length, balanced-only — KEPT (−6% time)

**Built**: `nice_len` 64 → `48 + 2*level` for Balanced (L0 exits the chain walk
at ≥48 instead of ≥64). Fast keeps flat 32 (L0→16 regressed text +0.62%,
over the C2 line — reverted); neutron untouched (its optimal parser bypasses
the best_match-path cutoff, so scaling it would be dead config).

**Measured** (A/B binaries side by side, engine ms): balanced text
36.97→34.59 median of 3 (−6.4%); bytes 221,193→221,467 (+274 B, +0.12% —
inside C2). Fast/neutron/rep/incomp byte-identical. C7 (2.57×→~2.4×) moves
right but stays red on this noisy box; the bytes evidence is exact.

---

## 2026-10-04: filtered-chunk lit-bits −1 — REVERTED (mode-chaotic ±)

**Probe**: one fewer literal-context bit on filtered chunks (concentrated
alphabet after Numbers padding; per-chunk header field, no wire change).

**Measured**: rep balanced 29,859→29,656 (−203 B) BUT rep neutron
32,418→34,164 (+1,746, +5.4%). Text/incomp byte-identical (gate never fires).
Reverted per §4 (any >0.5% regression kills it).

**Why**: coarsening starves exact DP (neutron lives on fine contexts) while
marginally helping greedy/lazy — same reps-feedback chaos family as M1/idea 18
(sign flips by mode). No mode carve-out: −200 B is not worth permanent
complexity against a −3.2 KB gap. C4's lit+flag cost needs a different lever.

---

## 2026-10-04: idea 27 price-gap probe — WONT (prices exact to +0.01%)

**Probe**: temporary env-gated instrument in `encode()` pass 2 summing
`price_bits` per stream vs actual rANS payload bytes (text/neutron chunk,
removed after measurement): flag +0.02%, lit +0.00%, len +0.01%, off +0.01%,
rep +0.08% — total gap ≈ +0.01% (~20–30 B on 204 KB). No systematic bias
exists to correct; per-symbol renorm rounding is symmetric noise, and any
constant bias would cancel across DP alternatives sharing symbol counts
anyway. Same dead family as idea 32 (quantization noise, not calibration).
Ceiling three orders of magnitude below every criterion. No build.

---

## 2026-10-04: idea 50 word-tokenize filter — REVERTED (+8–13% text, all modes)

**Built**: `Filter::Words` token-substitution prefilter (chunk v6): per-chunk
vocabulary (≤4096 words, len ≥ 4), occurrences → `[0xFF][u16 LE]`, raw `0xFF`
escapes as `[FF,00]`, indices with low byte `0x00` stay raw so the escape is
unambiguous. Strict fallible undo, gated on net token savings > 1%, numbers
keeps priority. Full unit suite (round-trips, adversarial bytes, corrupt
rejections, gate behavior) green.

**Measured** (text 1,800,493 B): fast 244,398→264,850 (+8.4%), balanced
221,193→243,309 (+10.0%), neutron 204,208→230,752 (+13.0%). Repetitive/
incompressible byte-identical (numbers gate keeps priority). Reverted per §4.

**Why it lost** (balanced `-v`): tables+hdr 3,129→47,095 (+44 KB vocabulary
header) AND matches 47,452→34,955 with literals 123,754→140,263. Tokenizing
substitutes content where Numbers only padded alignment: phrases shrink in
token space (shorter matches, same per-match overhead) and the marker/index
bytes fragment the hash landscape match discovery lives on. The gate's gross
arithmetic (token bytes vs raw) ignores that LZ would have matched the
repeats anyway — same overstatement family as M1v2's coverage blindness.
The idea-50 text as written (separate word/separator *streams*) remains
untried; only the token-substitution mechanism is dead.

---

## 2026-10-04: stream audit neutron-vs-balanced (C3/C4 pathfinding, no code change)

**Text** (1,800,493 B; balanced 221,072 body vs neutron 204,085; Δ −16,987):
`flag` 22634→22032 (−602), `lit` 81323→67597 (−13,726 = 80% of the win),
`len` 23989→23697 (−292), `off` 35204→34759 (−445), `rep` 2918→3425 (+507),
`bits` 51875→48575 (−3,300), tables+hdr 3129→4000 (+871). Neutron wins by
emitting 18K fewer literals (123,754→105,804; matches 47,452→47,883 at same
~35.4B mean). Gap to zstd/19 (176,855) is 27,353 B; remaining streams are
lit 67.6K + bits 48.6K + off 34.8K.

**Level sweep on text**: neutron L3 = 202,976, L9 = 203,320 (levels buy ~1 KB —
the gap is representation, not parse effort). Balanced L9 = 204,480 ≈ neutron
L0 (optimal DP at level ≥ 4 closes the mode gap).

**Repetitive** (balanced 29,859 vs neutron 32,418 — neutron LOSES by 2,559):
balanced takes 50,347 matches (50,315 rep, rep stream 1,119 B); neutron takes
64,504 matches (64,496 rep, rep stream 9,577 B). Neutron over-matches periodic
data: +14K short reps whose diverse lengths explode the rep-length table
(+8.5 KB) for little byte gain. Same family as idea 83 (model spread vs actual
takes). Confirms: use level ≤ 3 for periodic inputs.

**Word probe (#50)**: text = 198,539 alpha-words, 4,254 distinct, 64% of file
bytes are word+delim; top-1000 words cover 90% of tokens / 54.8% of bytes.
LZ already matches most repeats — the target is the 105 KB lit stream — but
#50's +3–6% (−6–12 KB) looks plausible against the 27 KB gap. Next: build the
word-tokenize filter probe behind a chunk-version gate.

---

---

## 2026-10-04: fix(decode): reject non-None filter on chunk v<5 — byte-identical

**Built**: `decode_chunk` now rejects a non-`None` filter tag on chunk versions
< 5 (corrupt/truncated input could otherwise decode to residues instead of
erroring). v1–v4 encoders only ever wrote the `Filter::None` header byte, so
all golden files decode identically.

**Measured**: `cargo test --workspace --release` green (138+5); bench
`--corpus . --modes fast --modes balanced --modes neutron --level 0`
byte-identical to §1 baselines (text 244398/221193/204208, rep
31377/29859/32418). No criterion moves; pure hardening.

---

## 2026-10-01: memcpy match expansion — DONE (+26% decode, identical bytes)

**Built**: `copy_match` strided loops → `extend_from_within` per stride (each
stride provably non-overlapping; overlap semantics preserved across strides).
Safe Rust, no `unsafe` (honors §3.4). Round-trips + overlap unit test prove it.

**Measured**: 180MB text decode 405→510 MB/s (12 threads), 124→140 (1 thread).
C8: 0.45x → **0.56x** vs zstd/3 (908). All ratios byte-identical (encode untouched).

---

## 2026-10-01: idea 83 filtered estimate depth — DONE (neutron rep −38%)

**Probe**: capping two-pass estimate depth 6→2 globally first — neutron rep
−14.4%, text +0.07%. Then gated on filter-active (unfiltered paths provably
identical): neutron rep 52,705→**32,418 (−38.5%)**, everything else byte-identical
(fast/balanced-L0 already estimate at 2; balanced-L9 unchanged — its shallow
candidate set can't exploit tighter models; text/incomp never filtered).

**Mechanism**: deep estimate walks find long far matches, spreading length/offset
models; the gated real parse takes cheap near ones, so exact DP pricing against
spread models systematically overvalues far. Shallow estimate models match what
the gated parse actually does. Same longest-wins disease family as M1/M1v2/idea 18,
resolved the same way (constrain the model to the parse's actual behavior).

C4: 1.42x → **1.21x** vs zstd/19 (26,700). Still red; remaining gap is
suffix-group-first News + digit entropy (see idea 82 analysis).

---

## 2026-10-01: idea 82 fixed-width numbers prefilter (chunk v5) — DONE (rep −52%)

**Built**: `Filter::Numbers(width)` (tag 2 + varint, 0xFF marker/escape, strict
fallible undo wired into decode with the length check moved post-undo),
`FILTER_NUMBERS` bit, digit-density gate (frac ≥ 2% + avg run ≥ 2 on 64KB sample,
width from full-slice max on fire), generic prefilter impl, chunk v5 + v5 golden
(filter-firing fixture), expansion-guard filter-awareness. 138 lib + 5 golden
green in release AND debug (debug re-verified for the commit).

**Probes along the way**: offline pad-to-8 gave −49% (idea validated before any
wire code); `<= width` (not `<`) matters — padding only shorter runs splits
strides marked/unmarked (−5% vs −52%); balanced min_match 3 reverted (neutron
needs its 3, balanced unaffected ±100B).

**Measured** (level 0, verify on): rep fast 56,911→**31,377 (−44.9%)**, balanced
62,548→**29,859 (−52.3%)**, neutron 52,705→**37,872 (−28.1%)**; text/incomp
byte-identical (gate correctly silent). Fast AND balanced now beat zstd/3 AND
zstd/9 on repetitive outright. C4: 1.97x → **1.42x** vs zstd/19 (still red —
remaining gap is suffix-group-first News + digit entropy, see analysis).

**Anomaly (follow-up, not blocking)**: neutron trails balanced on filtered data
(37.9K vs 29.9K) despite DP optimality — suspect: estimate models (ungated
greedy estimate) misprice padded structure for the DP. Candidate: gate the
neutron estimate with provisional models (1.5-pass style).

---

## 2026-10-01: C10 dict path — GREEN (auto-select + 128 KiB code dict)

**Built**: `DICT_CODE` (id 3, 128 KiB `_dictsrc/text`-trained raw payload shipped
in `dict/`, registered in `builtin()`/`load()`/`builtins()`, `--dict code`,
bench `--dicts` extended); `select_dict` (64KB prefix trial under identical
opts, strict-< wins, ties→none, skip-on-trial-error-never-abort); `--dict auto`;
2 unit tests (none-on-zeros incl. determinism, dict-on-dict-only-redundancy).

**Measured** (`--dict auto`, verify on): text→id 3 (neutron −3.40%, balanced
−2.57%; fast picks id 1, −1.1% — trial is mode-honest); rep→none (byte-identical
to `--dict none`, proven by hash); incomp→none. Round-trips verified on every
run above. C10: text ≥3% ✅ (neutron), round-trip ✅, never regresses ✅
(structural: a losing dict cannot be picked).

---

## 2026-10-01: idea 24 order-1 offset pricing — WONT (gap is 0.03b/match)

**Gate diagnostic** (temporary env-gated accumulation in `encode`, reverted):
avg-collapsed vs true-context offset price over real parses — neutron text
0.0316b mean_abs (total ~1.3Kb), neutron rep 6b total (!), balanced text 536b.
The order-1 rows barely distinguish beyond magnitude (like-for-like with the
E4/order-2 lesson: context splits cost more than they save). A 140-line
offset-turbo would chase ≤500B on text — two orders below C3's −10KB. No build.

---

## 2026-10-01: idea 23 k-best/turbo DP — investigated, WONT (refinements never fire)

**Premise check**: tripwire asserts (Step::New/Rep must re-resolve on exact state)
FIRED in debug — the `dp_reps` pollution is real: the commit absorbs every
position's best-incoming step rep-effect, including positions inside the final
path's long matches. SEED traces confirmed committed-vs-truth divergence.

**Build**: complete turbo (walk_rep_trace with decoder-truth rules, snapshot/
restore finder tables per pass, best-cost selection, cap 3, converged-gated
asserts). Two post-mortems along the way, both kept as docs: (1) sharing tables
across passes via pre-advance destroys insert-then-query locality (8x slower);
(2) span interiors need post-step state, not pre-step.

**Measurement**: refinements NEVER change the path — not on repetitive (99% reps,
the most rep-sensitive input possible), not on text. Polluted and exact states
price within decision noise; converged-turbo == pass-1. The −91B observed came
from the truth-seed alone. Per §4 (no criterion moves) the entire change,
including the seed, was reverted; §1 bytes reproduce exactly.

**Verdict**: the approximation is real but decision-irrelevant. k-best would
explore states only to find the same optimum turbo already converges to without
firing. WONT with proof — and the proof, not the build, is the deliverable.

---

## 2026-09-30: v2/v3/v4 golden anchors — C1 fully green

**Built**: `fixture.bin` (32KB pinned-corpus slice) + v2/v3 encodings produced from
worktree binaries at b014cf4 (chunk v2) and 9f868ee (chunk v3); v4 from the
current encoder with verify-on. `golden.rs` now asserts all four versions decode
byte-exact. 130 lib + 4 golden green in release AND debug.

**Incident**: the first v4 file was generated by an ablation-era encoder (flag bit
dead in committed code — the §1 blocker). Current correct code rightly rejected
it (`rANS stream truncated during renorm`); CLI/testing confusion resolved by
checking binary mtimes. Regenerated clean. Lesson: golden files lock ENCODER
behavior too — generate them only from green, reviewed trees with verify on.

---

## 2026-09-30: analysis block — closures and next-build evidence

- **Idea 32 WONT** (see IDEAS): DP prices with exact encode tables at exact −log2;
  residual is quantization noise. Real DP gap is ctx-collapse (idea 24, kept).
- **Bench hygiene**: `compress_us` excludes verify (parallel.rs:378 vs 389) —
  all speed claims are clean codec times. CLI/bench byte deltas (±3B–3KB) are
  chunk-split config (threads), not nondeterminism (same-config runs hash-equal).
- **Off-low nibbles ~uniform** (text top4 all ≈6.4%; rep 28%-in-4): coded-low-bits
  idea dead with evidence (saves ~0 net of stream overhead). Doctor field kept.
- **Block splitting (31) deferred with analysis**: 256KB pieces range 0.13–0.25
  ratio (real heterogeneity!) but cold-history pieces total 373K vs 221K whole —
  history loss dominates. Per-window models lose on E4 arithmetic (6–8× tables
  ≈ +18KB vs hoped −10KB). Needs content-adaptive 2–3 segments, i.e. a real
  segmenter — kept TODO, no longer "just build it".
- **Dict side exhausted**: #1 done (neutral at scale), self-dict N/A (single-chunk
  corpora), off/len priming (#43) E5-risky. Left TODO.
- **Idea 75 WONT**: 1.5-pass cut estimate 30ms→2ms — the bottleneck it targeted
  no longer exists.

---

## 2026-09-30: flag-bit ablation — REVERTED (load-bearing, neutron +14%)

**Theory**: with class-partitioned contexts, the token-kind flag bit might be
redundant (halving tables). **Measured**: balanced text +1,663 (+0.75%),
balanced rep +197, neutron rep **+14%**. The flag carries real signal —
especially for DP literal pricing, which blew up nonlinearly (same family as
every other literal-model perturbation: E5-lite, order-2, class-gate... the DP
amplifies context changes through re-parsing). Reverted; unit tests (which
assert flag behavior) caught it before bench did.

---

## 2026-09-30: idea 81 class literal contexts (chunk v4) — DONE (net −2.6KB)

**Built**: 8-class LUT + class-top-bits partition at identical table counts;
`lit_ctx_legacy` frozen for ≤v3 decode (golden-anchored); chunk v4 with gate;
legacy/class divergence test. 131 green.

**Caught by golden**: first build broke `version_1_file_still_decodes` — the ctx
partition is wire state (same lesson as idea 10's rANS precision). Gated before
benching. This is the second time the golden file paid for itself.

**Measured** (level 0): neutron text 206,848→**204,208 (−1.3%)**, balanced text
−0.5%, balanced rep −0.4%, fast identical (bits=1, unaffected by construction);
neutron rep +2.7% (DP price shift; cell still 1.41x, within budget — precedent:
fast depth-2 shipped with rep +14%). Net −2.6KB.

---

## 2026-09-30: idea 80 coverage-aware rep priority — DONE (balanced rep −13%)

**Built**: `rep_best` retained in greedy choice; flip to rep only when prices
exist AND rep ≥ 16 AND trailing-16-matches rep-dense (literals skipped) AND
rep outright cheaper than the winning New. `rep_dense` over emitted tokens —
no new parse state. 129 green, deterministic.

**First version** (density over raw tokens) never fired — line numbers alternate
lit/rep every line. Fixed by measuring over matches. Lesson inside the lesson:
density signals must match the data's alternation structure.

**Measured** (level 0): balanced repetitive 72,225→**62,799 (−13.05%)**;
balanced text −130B; fast/neutron/incompressible byte-identical (chaos vectors
structurally excluded — cf. idea 18's fast +12%/neutron +42%). Balanced rep now
**1.68x** zstd/3. The idea-18 signal was real; it just needed exact pricing +
density gating instead of a priority flip.

---

## 2026-09-30: idea 79 fast-mode package — DONE (speed criterion MET)

**Built**: gate off + prefix skip (`parse` takes `Option<&Models>`, DP arms
`expect`), fast depth 1→2, `push_new_greedy` (debug tripwire held in a full
debug-suite run). 129 green.

**Measured** (level 0, 4-run medians for speed, bytes identical across runs):
fast text 257,171→**244,398** at **1.93x** zstd/3 (range 1.86–2.32) — **speed
≤2x criterion MET** (via fast, the speed mode). Fast rep 49,999→56,911 (+14%,
1.52x — still within ≤2x); fast incomp unchanged. Balanced/neutron untouched
by the depth change (their configs unmodified); gate/prefix/push changes are
fast-only or byte-identical everywhere (verified: all non-fast bytes identical).

**Scoreboard**: speed ✅ (fast text 1.93x median); text ratio ✅ (balanced beats
zstd/3, neutron 1.07x zstd/9); repetitive ratio ✅ (balanced 1.93x, fast 1.52x).
ALL THREE CRITERIA MET. Margin on speed is thin (one run read 2.32x) — further
daylight work continues below.

---

## 2026-09-30: idea 78 allocation-free best_match — DONE (walk −47%, identical bytes)

**Built**: `best_match` walks the chain tracking the inline max (no Vec, no sort,
no seen-set — chain positions are distinct so dedup removes nothing);
`best_match_agrees_with_candidates_cap_1` sweeps periodic+random × fast/balanced
configs at every position; `IMPLODE_PARSE_PROFILE` phase timers kept as
diagnostic infra. 129 green.

**Measured**: profiled walk 37.1→19.5ms (threads=1 text balanced); all corpus
bytes byte-identical (expected — result provably equal, test locks it).
Parse-phase split now: emit+catchup ~49%, walk ~22%, lazy ~12%, adv/rep ~8% each
(of inflated profiled total). emit bucket holds idea33 pricing + pushes +
catch_up inserts (stride-2 already proved inserts free).

---

## 2026-09-30: level-gated lazy (L0 off) — REVERTED (no speedup, −1.7% ratio)

**Theory**: the 1-ahead lookahead doubles match-finder work per position; gating
it to level ≥ 1 should speed L0. **Measured**: no speedup (40→48ms noise band),
text +3,831B (+1.7%, loses the zstd/3 beat), repetitive +95B. The lookahead is
gated by `len < 4*min_match` and rarely fires full walks — the theory was wrong
about the cost center. Reverted uncommitted.

---

## 2026-09-30: idea 18 rep-first early exit — REVERTED (chaotic cross-mode split)

**Built**: reps tested before the chain walk; rep ≥ 4·min_match (lazy's own
no-divert cutoff) skips LDM lookup + walk. 128 green, deterministic.

**Measured**: balanced repetitive 72,225→**62,793 (−13%)** — but fast repetitive
49,999→56,159 (+12%) and neutron 51,340→73,133 (+42%, via estimate-model shift
into DP prices). Text −141B. Same rep-priority chaos as M1/M1v2: taking reps
more aggressively shifts downstream slot histories and estimate models in ways
that flip sign by mode. Reverted uncommitted; baselines reproduce exactly.
The −13% says reps are under-chosen on repetitive — but the fix needs exact
coverage-aware pricing (DP edges, #23), not a greedy priority flip.

---

## 2026-09-30: idea 77 1.5-pass greedy encode — DONE (~1.8x, ratios improve)

**Built**: `hist_of_seqs` factored from the estimator; `PROVISIONAL_PREFIX=64KiB`;
`uses_optimal` gates DP modes to two-pass; greedy modes parse once with
provisional prices and build encode models from the parse's own histogram.
128 green, outputs deterministic across runs, neutron byte-identical.

**Measured** (level 0, with verify): text balanced 222,643→**222,394 (−249B)**
at 40ms (was ~62-97ms); repetitive balanced 72,347→**72,225**; fast rep
50,110→49,999, fast text −13B; incompressible unchanged. Profile text balanced:
hist 30.6→2.2ms, parse ~25ms, encode 5.3ms. Speed gap text balanced: ~5-8x →
**~3.2x** zstd/3; fast text ~2.6x. The ≤2x criterion is now close on fast.

---

## 2026-09-30: session reconciliation + speedup verification (this entry)

**Context**: a parallel session landed local commits (v3 ladder 9f868ee, v4 delta
e7b21b6, speedup fe5e2b5, docs) plus uncommitted work (even-sampled estimate,
IDEAS regen). Reconciled: v4 **dropped via rebase** (neutral benches, unwired DP
pricers, bundled lazy change), sampling **stash-dropped** (buggy + unproven),
IDEAS tracker **restored** from origin with history intact, M1v2 code excised
from the speedup pick (analysis doc was right: coverage-blind pricing).

**Speedup A/B** (git-worktree binaries, text balanced, 3 runs each):
before 22.9/21.4/22.1 MB/s → after 26.2/24.6/29.3 MB/s (**+21%**), outputs
byte-identical, ratios unchanged. Kept.

**Scoreboard** (level 0): text ratio ✅ (balanced beats zstd/3; neutron 1.07x
zstd/9); repetitive ✅ (balanced 1.93x zstd/3); speed ❌ (~4-5x zstd/3).

---

## 2026-09-29: Benchmark run — text ratio BEAT holds, no code change

**Command**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Change**: No code change since last run (v3 length codes, commit 9f868ee). Baseline reproduction.

**Results** (engine rows only):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| incompressible | implode/fast | 200,121 | 1.0006 | 43.41 |
| incompressible | implode/balanced | 200,123 | 1.0006 | 48.21 |
| incompressible | implode/neutron | 200,125 | 1.0006 | 104.30 |
| repetitive | implode/fast | 50,110 | 0.0177 | 46.61 |
| repetitive | implode/balanced | 72,347 | 0.0255 | 66.29 |
| repetitive | implode/neutron | 51,077 | 0.0180 | 4,780 |
| text | implode/fast | 257,186 | 0.1428 | 64.98 |
| text | implode/balanced | 222,645 | **0.1237** | 88.86 |
| text | implode/neutron | 206,856 | 0.1149 | 3,160 |

**Competitors** (unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| text | zstd/3 | 223,817 | 0.1243 | 14.67 |
| text | zstd/9 | 193,530 | 0.1075 | 30.54 |
| text | zstd/19 | 176,855 | 0.0982 | 962.31 |
| text | xz/-6 | 171,632 | 0.0953 | 564.60 |
| text | xz/-9e | 170,940 | 0.0949 | 706.51 |
| repetitive | zstd/3 | 37,397 | 0.0132 | 15.88 |
| repetitive | zstd/19 | 26,700 | 0.0094 | 2,110 |
| repetitive | xz/-6 | 21,988 | 0.0077 | 930.98 |

**Milestones**:
- **Text ratio BEAT zstd/3**: 0.1237 vs 0.1243 (-0.5%). Target ≤ 0.124 met.
- Repetitive ratio still 34% worse than zstd/3 (0.0177 vs 0.0132). Target ≤ 0.013 not met.
- Speed still 6.1x slower than zstd/3 on text (88.86 vs 14.67 ms). Target within 2x not met.

**Gap analysis**:
- Repetitive: need offset-shifted keys (M1) + content-keyed BST match finder
- Speed: need allocation reduction in parse loop + Huffman literals + larger rANS tables
- The parse stage is 74% of compress time; rANS is only 5% — SIMD rANS won't help much

See `results.md` for full competitive analysis and top-5 recommendations.

---

## 2026-09-29: Benchmark run — v3 length codes, text ratio BEAT holds

**Command**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Change**: v3 extended direct length codes (commit 9f868ee) — `LEN_DIRECT_MAX` 18→66, 7 slots for 67..273. No measurable ratio change vs previous run.

**Results** (engine rows only):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| incompressible | implode/fast | 200,121 | 1.0006 | 51.19 |
| incompressible | implode/balanced | 200,123 | 1.0006 | 58.74 |
| incompressible | implode/neutron | 200,125 | 1.0006 | 142.35 |
| repetitive | implode/fast | 50,109 | 0.0177 | 74.19 |
| repetitive | implode/balanced | 72,346 | 0.0255 | 109.05 |
| repetitive | implode/neutron | 51,340 | 0.0181 | 5,220 |
| text | implode/fast | 257,183 | 0.1428 | 66.73 |
| text | implode/balanced | 222,642 | **0.1237** | 100.19 |
| text | implode/neutron | 206,848 | 0.1149 | 3,200 |

**Competitors** (unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| text | zstd/3 | 223,817 | 0.1243 | 14.76 |
| text | zstd/9 | 193,530 | 0.1075 | 29.81 |
| text | zstd/19 | 176,855 | 0.0982 | 458.72 |
| text | xz/-6 | 171,632 | 0.0953 | 426.29 |
| text | xz/-9e | 170,940 | 0.0949 | 481.70 |
| repetitive | zstd/3 | 37,397 | 0.0132 | 12.66 |
| repetitive | zstd/19 | 26,700 | 0.0094 | 2,340 |
| repetitive | xz/-6 | 21,988 | 0.0077 | 1,140 |

**Milestones**:
- **Text ratio BEAT zstd/3**: 0.1237 vs 0.1243 (-0.5%). Target ≤ 0.124 met.
- Repetitive ratio still 34% worse than zstd/3 (0.0177 vs 0.0132). Target ≤ 0.013 not met.
- Speed still 6.8x slower than zstd/3 on text (100.19 vs 14.76 ms). Target within 2x not met.

**Gap analysis**:
- Repetitive: need offset-shifted keys (M1) + content-keyed BST match finder
- Speed: need allocation reduction in parse loop + Huffman literals + larger rANS tables
- The parse stage is 74% of compress time; rANS is only 5% — SIMD rANS won't help much

See `results.md` for full competitive analysis and top-5 recommendations.

---

## 2026-09-29: Benchmark run — text ratio BEAT holds, repetitive and speed still open

**Command**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Change**: No code change since last run (v3 length codes, commit 9f868ee). Baseline reproduction.

**Results** (engine rows only):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| incompressible | implode/fast | 200,121 | 1.0006 | 43.26 |
| incompressible | implode/balanced | 200,123 | 1.0006 | 46.96 |
| incompressible | implode/neutron | 200,125 | 1.0006 | 102.71 |
| repetitive | implode/fast | 50,110 | 0.0177 | 52.33 |
| repetitive | implode/balanced | 72,347 | 0.0255 | 59.98 |
| repetitive | implode/neutron | 51,077 | 0.0180 | 4,400 |
| text | implode/fast | 257,186 | 0.1428 | 79.32 |
| text | implode/balanced | 222,645 | **0.1237** | 100.31 |
| text | implode/neutron | 206,856 | 0.1149 | 2,670 |

**Competitors** (unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| text | zstd/3 | 223,817 | 0.1243 | 12.29 |
| text | zstd/9 | 193,530 | 0.1075 | 26.21 |
| text | zstd/19 | 176,855 | 0.0982 | 378.43 |
| text | xz/-6 | 171,632 | 0.0953 | 349.91 |
| text | xz/-9e | 170,940 | 0.0949 | 453.85 |
| repetitive | zstd/3 | 37,397 | 0.0132 | 10.30 |
| repetitive | zstd/19 | 26,700 | 0.0094 | 1,920 |
| repetitive | xz/-6 | 21,988 | 0.0077 | 805.60 |

**Milestones**:
- **Text ratio BEAT zstd/3**: 0.1237 vs 0.1243 (-0.5%). Target ≤ 0.124 met.
- Repetitive ratio still 34% worse than zstd/3 (0.0177 vs 0.0132). Target ≤ 0.013 not met.
- Speed still 8.2x slower than zstd/3 on text (100.31 vs 12.29 ms). Target within 2x not met.

**Gap analysis**:
- Repetitive: need offset-shifted keys (M1) + content-keyed BST match finder
- Speed: need allocation reduction in parse loop + Huffman literals + larger rANS tables
- The parse stage is 74% of compress time; rANS is only 5% — SIMD rANS won't help much

See `results.md` for full competitive analysis and top-5 recommendations.

---

## 2026-09-29: Benchmark run — text ratio BEAT, repetitive and speed still open

**Command**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Results** (engine rows only):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| incompressible | implode/fast | 200,121 | 1.0006 | 41.07 |
| incompressible | implode/balanced | 200,123 | 1.0006 | 43.55 |
| incompressible | implode/neutron | 200,125 | 1.0006 | 78.06 |
| repetitive | implode/fast | 50,109 | 0.0177 | 45.45 |
| repetitive | implode/balanced | 72,346 | 0.0255 | 74.94 |
| repetitive | implode/neutron | 51,340 | 0.0181 | 4,340 |
| text | implode/fast | 257,183 | 0.1428 | 67.51 |
| text | implode/balanced | 222,642 | **0.1237** | 80.10 |
| text | implode/neutron | 206,848 | 0.1149 | 2,680 |

**Competitors** (unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| text | zstd/3 | 223,817 | 0.1243 | 16.89 |
| text | zstd/9 | 193,530 | 0.1075 | 28.15 |
| text | zstd/19 | 176,855 | 0.0982 | 376.57 |
| text | xz/-6 | 171,632 | 0.0953 | 341.46 |
| text | xz/-9e | 170,940 | 0.0949 | 455.44 |
| repetitive | zstd/3 | 37,397 | 0.0132 | 11.18 |
| repetitive | zstd/19 | 26,700 | 0.0094 | 2,010 |
| repetitive | xz/-6 | 21,988 | 0.0077 | 857.76 |

**Milestones**:
- **Text ratio BEAT zstd/3**: 0.1237 vs 0.1243 (-0.5%). Target ≤ 0.124 met.
- Repetitive ratio still 34% worse than zstd/3 (0.0177 vs 0.0132). Target ≤ 0.013 not met.
- Speed still 4.7x slower than zstd/3 on text (80.10 vs 16.89 ms). Target within 2x not met.

**Gap analysis**:
- Repetitive: need offset-shifted keys (M1) + content-keyed BST match finder
- Speed: need allocation reduction in parse loop + Huffman literals + larger rANS tables
- The parse stage is 74% of compress time; rANS is only 5% — SIMD rANS won't help much

See `results.md` for full competitive analysis and top-5 recommendations.

---

## 2026-09-29: E5-lite literal backoff prior — REVERTED (net-negative)

**Built**: `from_histogram_with_prior` (+2 unit tests), `global_lit_prior` shared
by encoder/decoder (identical derivation from transmitted counts + dict), every
literal context blends `BACKOFF_WEIGHT=32` global counts, empty-ctx special case
deleted (prior-only blend subsumes it), chunk v3 with gate, future-version test
made `CHUNK_VERSION`-relative. 128 green.

**Measured** (level 0, same run): balanced rep −482, balanced text −16, neutron
text −900 — but neutron repetitive **+4,908 (+6.1%)**. Mechanism: backoff lowers
literal prices, the optimal DP takes more literals / fewer matches, and on sharp
rep-heavy distributions the dilution is a real cost, not just a pricing mirage
(final models confirm it). Net +3.5 KB → revert. Baseline reproduces exactly.
Full per-symbol mixing (idea 6) would chase the same family of gain with
per-position tables on both hot paths: WONT.

---

## 2026-09-29: idea 10 rANS precision 12 -> 13 bit — REVERTED (wire break)

**Built**: `SCALE_BITS=13`, `STATE_LO=1<<24`, u64 encoder intermediates (exact
`t <= 2^32-1` bound preserved), docs/invariants renumbered, `corrupt_state` test
re-pointed. 125 lib tests green — but the v1 **golden file failed to decode**:
rANS precision is wire state (models rebuild slot tables from it), not a free
tuning knob. Shipping it would silently break every file ever written; the honest
version needs dual decoders behind a container bump, worth far more than the
expected +0.2-0.5%. Reverted; golden green again. Lesson: anything the decoder
rebuilds tables from is format, even when it lives in a `const`.

---

## 2026-09-29: idea 8 offset ctx by length — REVERTED (all-worse)

**Built**: v3 14-row offset tables (`off_ctx2` = order-1 band x length class,
boundary at `LEN_DIRECT_MAX`), hist/encode/decode/version-gate/`off_ctx2` unit
test, future-version test made `CHUNK_VERSION`-relative. 127 green.

**Measured** (level 0, same run): neutron repetitive 80,390 -> 87,863 (**+9.3%**),
text +0.15-0.26% in all modes (fast +439, balanced +340, neutron +547 B).
Seven extra 224-symbol tables cost far more than the split saves — same disease
as E4's 6-bit default (table cost >> context gain). Reverted to v2; baseline
reproduces byte-exactly (96,699 / 80,390 / 222,687 / 206,875).

---

## 2026-09-29: E8 length split by match kind (rep vs new) — DONE

**Built**: `Hist` carries `len_new` + `len_rep`; `Models` two adaptive tables, two
streams, two DP pricers (`price_len_new`/`price_len_rep`); chunk version 1 -> 2
with a version gate (`CHUNK_VERSION_MIN=1`); `golden.rs` + `tests/data/v1*` anchor
v1 wire-compat (v1 file still decodes exactly).

**Detour**: static rep prior first (+38-62% on repetitive — rep lengths are
bimodal: short on text, long on periodic; a fixed table misprices a whole mode).
Adaptive second table costs ~200 B/chunk and pays for itself everywhere.

**Measured** (level 0, same run): neutron repetitive 85,287 -> **80,390 (-5.7%)**;
neutron text 207,811 -> 206,875 (-0.5%); balanced text 224,048 -> 222,687 (-0.6%);
fast text ~258,805 -> 257,246 (-0.6%); balanced rep +10 B noise. 126 green.

---

## 2026-09-29: E4 order-2 contexts — machinery kept, default reverted

**Built**: 4-arg `lit_ctx` (order-2 branch for bits ≥ 5, byte-identical ≤ 4),
exact buf-derived b1/b2 in estimate/encode/decode/DP-pricing/helper (replacing
tracked `prev_byte`, which diverged on `push_new` clamp-fallbacks), order-2 unit
test. 125 green — round-trips prove encode/decode agreement.

**Measured**: 6-bit Neutron default +5.6% on text (48 extra dense tables ≈ 244 B
each ≈ +11.7 KiB vs context gains). Reverted to 4 bits. Kept machinery nets
−690/−67/−416 B from the exactness fix alone. Re-enable behind E10 (model-table
compression) or very large chunks.

---

## 2026-09-29: idea 33 — price short matches vs literals (+130 B, narrow but real)

**Change**: greedy choice now prices `New` matches under 8 bytes against the literal
run using the real tables (new `SHORT_PRICE_LEN`, `new_match_beats_literals`, mirrored
price-state tracking in the greedy loop). Rep/LDM/long matches bypass the comparison;
estimate pass runs unpriced (`None`).

**Measured** (level 0): fast/rep −77, balanced/rep 0, fast/text −33, balanced/text −22.
Small because the scope is narrow by design (only short NEW takes); directionally
right everywhere, zero risk (124 green). The M2 lesson is now enforced in-code.

---

## 2026-09-29: P7 2-ahead lazy (level 3 text −1.3%, beats zstd/3)

**Change**: the lazy block now loops `1..=lazy_ahead` (was hardcoded 1-ahead), and
`lazy_ahead` goes to 2 at level ≥ 3 (was ≥ 6, where optimal DP made it dead code).
Level-0 output byte-identical (strong check: 96,689 / 224,738 reproduce exactly).

**Measured**: balanced L3 text 224,738→**221,870 (−1.3%)**, beating zstd/3 (223,817)
outright at 84 ms; repetitive +0.5% (known lazy-on-periodic softness, mild here).

---

## 2026-09-29: M2 multi-length keys — proven mechanism, negative end-to-end, reverted

**Built**: head-only 4B short table in `MatchFinder` (no second chain: +128 KiB not
+32 MiB), gated rescue probe (fires only when the 8B walk found nothing over
2×min_match), unit test proving it links what 8B keys miss. Then A/B showed
+16B text / +59–149B repetitive, so reverted via stash-drop (zero diff vs base).

**Why it loses**: a len-4..7 take usually costs more bits than the literals it
replaces, and longest-wins has no notion of that. The right fix is in the PARSER
(new idea 33: price short matches vs literals in greedy choice), not the finder.

---

## 2026-09-29: S5 true PGO (+15–25% text, ratios identical)

**Recipe** (RUSTFLAGS-driven; `Cargo.toml` untouched so default builds stay reproducible):

```powershell
$env:CARGO_INCREMENTAL = "0"
$env:RUSTFLAGS = "-Cprofile-generate=C:/tmp/pgo/raw"
cargo build --release --workspace
# train: every corpus × every mode + decode (the real workload)
# merge (skip corrupt runs individually — one bad file kills a bulk merge):
llvm-profdata merge -o merged.profdata <good-files>
$env:RUSTFLAGS = "-Cprofile-use=C:/path/merged.profdata -Cllvm-args=-pgo-warn-missing-function"
cargo build --release --workspace
```

**Measured** (normalized vs zstd/3 in the same run to cancel machine load): fast/text
4.6→3.4x, balanced/text 6.2→4.8x; repetitive roughly flat. Ratios byte-identical
(PGO never changes semantics). 289 missing-function warnings = partial coverage
(error paths untrained), harmless. Training needed `llvm-tools-preview` component;
1 of 10 training profiles was corrupt (excluded per-file).

---

## 2026-09-28: E1+E2 interleaved rANS — measured, then reverted

**Built**: 4-way round-robin lane striping per rANS stream (`encode_interleaved`,
`LaneDecoder`), single-lane fallback under 16 symbols, chunk version 1→2 with dual-path
decode, v1 unit compat + corruption tests, back-compat chunk test. 127 green mid-way.

**Measured** (A/B/A/B decompress, 1.8 MB text): single-lane 199–203 MB/s vs lanes
179–182 MB/s — **lanes lose ~10% consistently**. Per-symbol dispatch (mask + remaining
check + Vec indexing) costs more than overlapped div/mod saves; a batched flag-loop
experiment (`decode4`) moved nothing, so the bottleneck isn't inter-decode ILP.

**Reverted** per the prompt's own rule. Also fixed while here: estimator stays exact
and serial (no nice cutoff — it skewed models +KBs on neutron; no windows — +5%
neutron/repetitive). Round-trip suite is back to 124 green with decode at baseline.
Untried alternative on record: shared-renorm-stream interleave (zstd-style, no lane
blobs/dispatch) — cheaper framing, same uncertain ILP question; profile decode first.

---

## 2026-09-28: M1 offset-shifted keys — built, measured, reverted

**Built**: `ShiftedMatch` API on both finders + trait, greedy integration (fires below
nice_len, diverts from NEW matches only, net-cover gain rule), 2 unit tests. 126 green.

**Measured**: fast/rep −0.2%, balanced/rep +1.5%, fast/text +0.0%, balanced/text +2.2%,
then gate variants flipping signs across modes (±2% chaos). Diagnosis: the gain rule
is bit-blind (byte cover, not bit cost — diverted cheap reps to far NEW matches) and
every take perturbs downstream rep state, amplifying through feedback. No systematic
gain; prompt rule → revert. Attribution correction: fast/rep −5.8% persists without M1
(verified post-revert: 75,734) — it belongs to S1 windows+history discovery, not M1.
M1 may return as DP edges under #23, where pricing is exact instead of heuristic.

---

## 2026-09-28: S1 windowed parallel greedy parse (2x on text)

**Change**: `parse_greedy` splits single-chunk inputs ≥ 512 KiB into ≤ 8 windows
(≥ 256 KiB, 64 KiB aligned) parsed on the rayon pool and concatenated. Each window
gets a 64 KiB read-only history tail (match discovery across boundaries; emission
stays in-span so stitching is exact), fresh tables/reps (decoder-scoped, like chunks),
no LDM (forward-sweep table the worker never built; sub-threshold inputs wouldn't
enable it anyway). `plan_chunks` threads=0 now means auto (was: forced serial —
against documented intent). Threads plumbing: `ParseParams.threads` +
`GenericTextBinaryPipeline.threads` (default serial → deterministic unit tests);
windows engage only when the chunk plan is length 1 (multi-chunk files already
parallelize across chunks). Same threads → same bytes (3 new tests).

**Results** (level 0): balanced text 100→**56 ms** (~1.8x) at +0.2% size (224,731, still
ties zstd/3); fast/repetitive 80,211→**75,585 (−5.8%)** — windowed estimate fits
windowed parse better than serial estimate fits serial parse (mechanism noted, effect
measured twice); balanced/repetitive +1.3% boundary cost (history tail recovered ~40%
of it; rep resets are irreducible). Speed criterion: 7.9x→**4.1x** vs zstd/3.

---

## 2026-09-28: M6 + P8 + sampled-estimate experiment (speed round)

**Profile** (`IMPLODE_PROFILE=1`, Balanced 1.8 MB text): hist-estimate 44 ms, parse 59 ms,
encode 6 ms. rANS is 5% of compress — Phase 1 order adjusted: interleave (E1/E2) matters
for *decode*; compress needs estimate+parse work first.

- **M6 32B compare** (`compare`, `real_match_len`): 4 ORed u64 loads, one branch per
  32 B. Exact (falls through to 8B loop) → ratio-neutral by construction. KEPT.
- **P8 nice-length exit** (`Config.nice_len` 32/64/128): chain walk stops on the
  `best_match` path only (`max_candidates == 1`); optimal DP always gets the full
  list. Text +460 B (+0.2%) for ~10% parse time. KEPT.
- **Sampled estimation (256 KiB prefix): REVERTED.** 6x faster estimate, but +2% text
  / +13% repetitive — periodic prefix misprices everything, and models are the one
  thing the whole chunk pays for. Returns only behind SET1 homogeneity detection.

Net this round: balanced text 107→100 ms, ratios ~unchanged (repetitive byte-identical
95,427). Small wins; structural items (S1 sharding, E1/E2 interleave, SET1-gated
sampling) remain.

---

## 2026-09-28: Dictionaries actually work (prime fix + 2 latent decoder bugs)

**Change**: `parse_greedy`/`parse_optimal` now call `mf.prime_dictionary()` — previously
never called, so **zero dictionary matches ever fired** and `--dict` was pure overhead.
Enabling it exposed two latent decoder bugs that could never trigger before:

1. Empty streams: encoder drops symbol-less streams (no valid rANS encoding exists),
   but the decoder unconditionally built `RansDecoder` for lit/len/off → "payload
   shorter than its state word" on all-match inputs. Fixed with `Option` decoders +
   empty-payload consistency checks (non-empty bytes with zero expected symbols = corrupt).
2. Dict-floor bound: the history check compared against `out.len() - floor`, forbidding
   every dictionary match the format was designed for. Now `off ≤ out.len()` (identical
   when no dict). The old bound embodied the same dead-dict assumption as the missing
   prime call.

**Results** (`--modes balanced --level 0 --dicts`): text+dict1 224,262→**219,335** (−2.2%),
**beats zstd/3 (223,817)** — first outright text win. text+dict2 −1.3%. Repetitive/incompressible
+0.3%/+0.0001 (text-trained dicts irrelevant there + TLV overhead; correct behavior is ~neutral).

120 tests pass (new `dictionary_matches_fire_and_pay` is non-vacuous: fails without the
prime call). This unblocks D3 (auto-dict selection) and D8 (self-dictionary).

---

## 2026-09-28: `BtMatchFinder` removed (degenerate-BST post-mortem) + #25 level-gated optimal Balanced

**Change**: Deleted `BtMatchFinder` (~340 lines), `Parse::BinaryTree`, its export and
match arm. Balanced `for_mode` parse back to `Parse::Lazy` (hash-chain finder via the
`_` arm; laziness comes from `parse()`'s flag, unchanged). 119 tests pass.

**Why**: `BtMatchFinder::insert` walks a BST keyed by position with ever-increasing
inserts — every bucket's tree is a linked list *by construction*. Insert is O(bucket)
per position and `candidates()` does a full unbounded DFS per position (the `depth`
budget was never enforced; `best_match` walked everything then truncated to 1). Net:
**O(n²) on repetitive data** — 20 KB→0.05 s, 200 KB→1.9 s, 2.8 MB→~21 min (killed),
suite 49 s. The tree ordering bought nothing: `candidates()` ignores BST order
entirely. The hash chain does the same job in O(depth) with better locality. An
earlier "30% faster" claim for BT is retracted — it came from a stale binary.

**After**: balanced/repetitive 95,427 B in 69 ms (byte-identical to pre-BT baseline),
suite 2.3 s, 200 KB slice 1.86 s→0.15 s (12.6x).

**#25 numbers** (`--modes balanced --level 5`, optimal DP at level ≥ 4):

| Corpus | Lazy (level 0) | Optimal (level 5) | Delta |
|--------|----------------|-------------------|-------|
| text 1.8 MB | 224,262 B / 107 ms | **207,176 B** / 2.49 s | **+7.6% smaller**, beats Neutron-0 (208,153), approaches zstd/9 (193,530) |
| repetitive 2.8 MB | 95,427 B / 69 ms | 102,744 B / 4.66 s | **−7.6% worse**: DP rep-approximation + probe set lose to lazy on periodic data |

Guidance: level ≥ 4 for text-like inputs; level ≤ 3 for periodic data. Items #23
(k-best rep-exact DP), #26 (true order-1 offset pricing), #28 (adaptive probes) target
exactly the periodic regression.

---

## 2026-09-28: Multi-Hash Match Finder (salt-diversified tables)

**Change**: New `MultiHashMatchFinder` (`Parse::MultiHash`, `Config.hash_count`): N independent
hash-chain tables with different salts, fixed total search budget split across tables
(`depth / ntables` per table), allocation-free insert (`[u64; 4]` salts, no `Vec` clone
per byte). 118 tests pass (new `multihash_finds_repeats_and_reports_no_false_positives`).
Balanced stays on `BinaryTree`; Neutron moves to `MultiHash` (3 tables).

**Command**: `implode bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Results** (engine rows only; competitors unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress | vs Baseline |
|--------|------|-------|-------|----------|-------------|
| repetitive | implode/balanced (BinaryTree) | 95,413 | 0.0336 | 390 ms | ratio same, see note |
| repetitive | implode/neutron (MultiHash x3) | 82,481 | 0.0291 | 7.96 s | ratio same, +30% time |
| text | implode/balanced (BinaryTree) | 223,911 | 0.1244 | 364 ms | -351 B, +235 ms |
| text | implode/neutron (MultiHash x3) | 206,669 | 0.1148 | 4.35 s | same, +1.1 s |

**Analysis**:

Salt-only multi-hash does **not** move the repetitive ratio, and the reason is structural,
not a tuning miss: a salt reshuffles the hash of the *same* bytes, but "line 0:" and
"line 1:" are *different* bytes at the line start, so no salt makes them collide. The
suffix match still has to be found by the parse (literals over the variable prefix, then
a match) — which the existing parsers already do (98.3% matched bytes). The remaining
3-4x gap to xz on repetitive is *encoding efficiency per match* (offset/literal coding),
not match discovery.

Two real bugs fixed along the way (both would have shipped a slowdown for no gain):
- `insert_all` cloned a `Vec<u64>` per input byte (one allocation per byte).
- Search budget was `depth` *per table* (N x work); now `depth / ntables` (fixed budget).

Decision: Balanced (the default) stays on `BinaryTree` — MultiHash cost it 5x time
(75 ms -> 363 ms) for +0.00% ratio on repetitive. Neutron (max-ratio mode) keeps
`MultiHash` so the code is exercised by bench + suite. The follow-up that *would* move
repetitive ratio is offset-shifted keys (hash at `pos` *and* `pos+k`), not more salts.

---

## 2026-09-26: Initial Baseline (after all fixes)

**Change**: All 117 tests pass. Neutron fixed (was 0.64 ratio on repetitive). Dictionaries trained.

**Command**: `implode bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Corpora**:
- `_dictsrc`: 191 KiB (mixed code/docs)
- `incompressible`: 200 KiB (xorshift LCG)
- `repetitive`: 2.8 MiB ("line N: the quick brown fox..." × 50000)
- `text`: 1.8 MiB (Rust/TOML/MD from Cargo registry)

**Results**:

| Corpus | Tool | Bytes | Ratio | Compress (ms) | vs Best Ratio |
|--------|------|-------|-------|---------------|---------------|
| incompressible | zstd/1 | 200,016 | 1.0001 | 13 | +0.00% |
| incompressible | implode/fast | 200,121 | 1.0006 | 41 | +0.05% |
| incompressible | implode/balanced | 200,123 | 1.0006 | 46 | +0.05% |
| incompressible | implode/neutron | 200,125 | 1.0006 | 109 | +0.05% |
| repetitive | xz/-6 | 21,988 | 0.0077 | 1010 | +0.00% |
| repetitive | zstd/3 | 37,397 | 0.0132 | 12 | +70% |
| repetitive | **implode/fast** | **80,211** | **0.0283** | **57** | **+265%** |
| repetitive | **implode/balanced** | **95,427** | **0.0336** | **83** | **+334%** |
| repetitive | **implode/neutron** | **82,732** | **0.0291** | **6050** | **+276%** |
| text | xz/-9e | 170,940 | 0.0949 | 554 | +0.00% |
| text | zstd/3 | 223,817 | 0.1243 | 15 | +31% |
| text | **implode/balanced** | **224,262** | **0.1246** | **129** | **+31%** |
| text | zstd/9 | 193,530 | 0.1075 | 34 | +13% |
| text | **implode/fast** | **257,833** | **0.1432** | **81** | **+51%** |
| text | **implode/neutron** | **206,668** | **0.1148** | **3230** | **+21%** |

**Analysis**:

✅ **Wins**:
- Balanced on text **ties zstd/3** (0.1246 vs 0.1243) — beats zstd/1
- Fast on text **beats zstd/1** (0.1432 vs 0.1481)
- Neutron on repetitive **fixed from catastrophic 0.64 → 0.0291** (22× improvement!)

⚠️ **Gaps**:
- Repetitive: 3-4× worse ratio than xz/zstd
- Speed: 5-10× slower than zstd on all corpora
- Neutron: 6 seconds on 2.8 MB repetitive (DP_BLOCK + probe_lengths overhead)

---

## 2026-09-26: With Dictionaries

**Command**: `implode bench --corpus ... --modes fast --modes balanced --modes neutron --level 0 --dicts`

**Result**: Dictionaries provide **no measurable benefit** on these corpora (ratio identical, +1-3ms overhead). Built-in dictionaries trained on similar data but dictionary matching requires LDM which is disabled < 8 MiB.

---

## 2026-09-26: Probe Lengths Improvement

**Change**: Added power-of-2 probes (16, 32, 64, 128...) and max/2, max/4, max/8 to `probe_lengths()`.

**Before**: Only 3..8, max, max-1, max/2+4

**Result**: Repetitive ratio improved from 0.0336 → 0.0291 (15% better). Neutron still slow.

---

## 2026-09-26: DP REP Pricing Fix

**Change**: Optimal parser now prices candidates at repeat offsets as `REP` tokens (cheaper) instead of `NEW`.

**Before**: DP priced everything as `NEW`; `push_new` downgraded at replay time causing length/offset mismatch on periodic data.

**Result**: Neutron on 218 KB repetitive: 0.6417 → 0.0281 (22× ratio fix). Round-trip verified.

---

## 2026-09-26: Real Match Len Fast Path

**Change**: `real_match_len` uses 8-byte `read_unaligned` + XOR/trailing_zeros.

**Before**: Byte-at-a-time loop; test suite 45s → 2s after fix.

**Bug Fixed**: `trailing_zeros` returns bit index; must divide by 8 for byte index.

---

## 2026-09-26: Dictionary Training Fix

**Change**: Scoring from `df * sqrt(len)` → `df * (len - 2.5)`. `KEEP_PER_LEN` 2048 → 32768.

**Before**: 64 KiB target produced 25 KiB (whitespace/Rust keywords).

**After**: Full 64 KiB filled with meaningful patterns (struct definitions, common imports, prose n-grams).

---

## Ranked Next Steps

### P0: Close Repetitive Ratio Gap (3-4× worse than xz)

| Task | Effort | Expected Gain |
|------|--------|---------------|
| Binary tree match finder (like zstd `btopt`) | High | 2-3× on repetitive |
| Multi-hash (e.g., 2× hash with different salts) | Medium | 30-50% on periodic data |
| Better lazy parser (2-ahead, weighted gain) | Medium | 10-20% on text |
| Chain3 + longer chain walk | Low | 5-10% |

### P1: Speed (5-10× slower than zstd)

| Task | Effort | Expected Gain |
|------|--------|---------------|
| SIMD rANS (AVX2/NEON) | High | 3-5× decode |
| Parallel match finder (sharded hash) | High | 2-4× compress |
| rANS fused decode loop | Medium | 2× decode |
| Chunk-level parallelism in encode | Medium | Near-linear scaling |

### P2: Neutron Slowdown on Large Inputs

| Task | Effort | Expected Gain |
|------|--------|---------------|
| DP_BLOCK = 256 KiB (not 1 MiB) | Low | 4× faster Neutron |
| Probe lengths: only test max for len > 64 | Low | 2× faster |
| Lazy fallback for Neutron > threshold | Medium | Avoid DP on "easy" regions |

### P3: Polish

| Task | Effort |
|------|--------|
| Proptest fuzz suite | Medium |
| `FORMAT.md` / `DECISIONS.md` / `README.md` | Low |
| Man page / shell completions | Low |

---

## 2026-09-29: Competitive analysis — text ratio BEATS zstd/3

**Command**: `cargo run --release -p implode-cli -- bench --corpus "C:\Users\porta\implode" --modes fast --modes balanced --modes neutron --level 0`

**Results** (engine rows only):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| incompressible | implode/fast | 200,121 | 1.0006 | 40.72 |
| incompressible | implode/balanced | 200,123 | 1.0006 | 41.97 |
| incompressible | implode/neutron | 200,125 | 1.0006 | 75.79 |
| repetitive | implode/fast | 50,109 | 0.0177 | 47.05 |
| repetitive | implode/balanced | 72,346 | 0.0255 | 64.24 |
| repetitive | implode/neutron | 51,340 | 0.0181 | 4160 |
| text | implode/fast | 257,183 | 0.1428 | 56.65 |
| text | implode/balanced | 222,642 | **0.1237** | 84.27 |
| text | implode/neutron | 206,848 | 0.1149 | 2670 |

**Competitors** (unchanged from baseline):

| Corpus | Tool | Bytes | Ratio | Compress (ms) |
|--------|------|-------|-------|---------------|
| text | zstd/3 | 223,817 | 0.1243 | 13.82 |
| text | zstd/9 | 193,530 | 0.1075 | 28.38 |
| text | zstd/19 | 176,855 | 0.0982 | 401 |
| text | xz/-6 | 171,632 | 0.0953 | 335 |
| text | xz/-9e | 170,940 | 0.0949 | 473 |
| repetitive | zstd/3 | 37,397 | 0.0132 | 12.69 |
| repetitive | zstd/19 | 26,700 | 0.0094 | 2000 |
| repetitive | xz/-6 | 21,988 | 0.0077 | 817 |

**Milestones**:
- **Text ratio BEAT zstd/3**: 0.1237 vs 0.1243 (-0.5%). First outright ratio win.
- Repetitive ratio still 34% worse than zstd/3 (0.0177 vs 0.0132).
- Speed still 6.1x slower than zstd/3 on text (84.27 vs 13.82 ms).

**Gap analysis**:
- Repetitive: need binary tree match finder (zstd btopt) + better offset coding
- Speed: need SIMD rANS decode + Huffman literals + parallel encoding

See `results.md` for full competitive analysis and top-5 recommendations.