# 83 Ideas to Make Implode's Models Way Better

"Models" = everything statistical: literal/offset/length distributions, match finder,
parser cost model, dictionaries, prefilters. No idea is a bad idea — each gets a
status: `TODO` / `DOING` / `DONE` / `WONT` (with reason). Ratio impact is estimated;
everything lands only with a green suite + benchmark entry.

Legend: `[R]` ratio, `[S]` speed, `[Q]` quality-of-life. `(+2-5%)` = expected gain.

---

## A. Entropy models (1–12)

1. **Dictionary-primed literal histograms** `[R +0.5-2%]` — seed the global literal
   fallback (and empty contexts) with built-in/custom dict byte counts. Encoder-only
   change (models ride the stream), so zero correctness risk. Status: `DOING`.
2. **SIMD rANS decode (AVX2/NEON)** `[S 3-5x decode]` — 4–8 interleaved streams,
   branch-free renormalize. Hot loops already isolated. Status: `WONT` (§3.4
   binding invariant: stable Rust only, no `std::simd`, no nightly. The entire
   idea is unbuildable under the mission spec; scalar path is division-free
   table-driven rANS already).
3. **Interleaved rANS encode** `[S 2x compress]` — 4-way interleaving for ILP in the
   hot loop. Status: `TODO`.
4. **tANS for the flag stream** `[R +1%, S]` — 8-symbol alphabet is ideal for tabled
   ANS; faster tables, better fit than rANS-4K. Status: `TODO`.
5. **Order-2 literal contexts for Neutron** `[R +2-4%]` — 6–8 context bits
    (prev 2 bytes + flag). Table cost amortized at Neutron effort. Status: `MACHINERY KEPT, DEFAULT REVERTED` (2026-09-29: 6-bit default +5.6% text; exact plumbing kept).
6. **Context mixing (PAQ-lite) for literals** `[R +3-7% on text]` — mix 2–3 weak
   contexts with learned weights instead of picking one. Status: `WONT` (2026-09-29: E5-lite backoff trial net-negative, see log; full per-symbol mixing needs per-position tables on both hot paths for the same family of gain).
7. **RLE-aware literal precode** `[R +1-3% on runs]` — detect runs, code (byte, count)
   instead of N literal symbols. Status: `WONT` (2026-09-29: measured runs 16.5% text / 0.14% rep, but runs >= min_match=4 already parse as matches and idea 33 prices exactly those shorts vs literals — RLE token would duplicate that path for a strict subset).
8. **Offset context by match length** `[R +1-2%]` — long matches skew far; short
   matches skew near. Second-order row split. Status: `TODO` (2026-09-29: tried v3 14-row split, REVERTED all-worse — see log).
9. **Length context by match kind (rep vs new)** `[R +1%]` — rep lengths and new-match
   lengths have different distributions; split the model. Status: `DONE` (2026-09-29: adaptive split, chunk v2, v1 golden; neutron rep -5.7%, text -0.5% all modes).
10. **16-bit rANS precision option** `[R +0.5-1%]` — `SCALE_BITS=16` for large chunks
    where table cost amortizes. Status: `WONT` (2026-09-29: precision is wire state, not a knob — 13-bit trial broke the v1 golden file; dual-decoders cost more than +0.5% is worth).
11. **Compress the model tables** `[R +0.2-0.5% on small files]` — default-table
    fallback: if a table is within epsilon of uniform/fixed, send 1 flag bit instead
    of the table. Status: `WONT` (2026-09-29: wire is already sparse pair-lists; an empty table costs 3 bytes, so the flag-bit scheme saves single bytes per table against a version bump).
12. **Adaptive (single-pass) entropy coding** `[S 1.5x compress]` — forward-adaptive
    rANS with periodic resync instead of two-pass estimate. Trades ~1% ratio for no
    estimate parse. Status: `TODO`.

---

## B. Match finder (13–22)

13. **Offset-shifted keys** `[R +5-15% on variable-prefix repetition]` — hash at `pos`
    *and* `pos+k` (k = 4..8); a hit at `pos+k` becomes literals + long match. The real
    fix for `line N:`-style data (salts alone can't match differing bytes).
    Status: `TODO` (2026-09-30: greedy M1v2 tried with bit-cost pricing — REVERTED,
    3.7x worse on repetitive: compared shifted vs primary *cost* without matching
    *coverage*, diverting to fewer bytes. See log. May return as DP edges (#23)
    where coverage is exact).
14. **Multiple key lengths (4B + 8B tables)** `[R +2-5%]` — short table catches short
    matches the 8-byte key misses; standard zstd technique. Status: `WONT`
    (2026-10-10: rebuilt M2-shape rescue + idea-33 takes — the untested combo —
    rep byte-identical, balanced text +317 B, speed ~2× worse (per-insert second
    hash). Profitable shorts among 8B-misses ≈ zero; inserts hotter than assumed.
    See log).
15. **Suffix array for Neutron** `[R +2-4% on repetitive]` — exact longest match,
    no chain-depth cutoff. Status: `WONT` (2026-10-10: exact-vs-chain prize probe —
    +38% match bytes rep / +17% text at sampled positions, but extensions code
    sublinearly and overlap, ceiling ≈ hundreds of bytes vs 27 KB / 3.2 KB gaps;
    multi-salt already recovers ~nothing. Discovery is not binding, coding is.
    See log).
16. **Binary tree everywhere** `[R +1-2%, S]` — `BtMatchFinder` already exists; wire it
    as an option for Balanced and measure vs hash-chain. Status: `WONT` (§3.5
    binding invariant: `BtMatchFinder` was REMOVED as O(n²) by construction —
    degenerate BST — with a never-re-add rule. Rewiring it would violate the
    mission spec itself; hash-chain is strictly better).
17. **Lazy + optimal hybrid** `[R +1%, S]` — lazy prefilter marks "easy" regions, DP
    runs only on hard windows. Status: `WONT` (2026-10-10: Pareto argument —
    hybrid sits between lazy and full-optimal on both axes, and full-optimal
    balanced (204,480) still misses C3's balanced clause (≤193,553), so no
    hybrid point flips anything while any DP fraction deepens red C7. Splice
    safety proven along the way: windowed parses replay through global rep
    state via slot-0 convergence — pinned by a new regression test. See log).
18. **Rep-aware candidate boosting** `[S]` — test rep distances *before* the chain walk;
    early exit when a rep covers the position. Status: `TODO` (2026-09-30: tried
    exit at rep ≥ 4*min_match — REVERTED uncommitted: balanced rep −13% but fast
    +12%, neutron +42% via estimate-model shift. Rep-priority chaos, same family
    as M1. The −13% hints reps are under-chosen, but the lever needs exact
    pricing, i.e. DP edges #23).
19. **32-byte long-match fast path** `[S]` — `memcmp`-style 32B compare before the
    8B loop in `compare()`/`real_match_len()`. Status: `TODO`.
20. **Warm tables across chunks** `[R +0.5-1%]` — carry the last N KiB of match history
    across chunk boundaries (decode stays parallel; only the *search* overlaps).
    Status: `TODO`.
21. **Content-defined chunking** `[R +1-3%]` — split at low-entropy boundaries (Rabin)
    instead of fixed sizes, so matches don't die at arbitrary cuts. Status: `TODO`.
22. **Dictionary key deduplication** `[S]` — skip re-inserting identical dict keys;
    smaller tables, faster prime. Status: `TODO`.

---

## C. Parser (23–32)

23. **k-best DP states (rep-exact parsing)** `[R +1-3%]` — carry K rep states instead
    of one `dp_reps` approximation; kills the whole approximation class of bugs.
    Status: `WONT` (2026-10-01: fully investigated, not built. Tripwires + SEED traces
    proved the pollution mechanism real (commits absorb non-path positions' effects),
    but a complete turbo implementation (trace-iteration to exact fixpoint, snapshot/
    restore finders, locality post-mortem) showed refinements NEVER fire on rep or
    text — polluted and exact states price within decision noise of each other, so
    converged-turbo == pass-1 and k-best would find the same optimum. −91B came from
    the truth-seed alone (reverted per §4: no criterion moves). The approximation is
    real but decision-irrelevant. See BENCHMARKS post-mortem).
24. **True order-1 offset pricing in DP** `[R +1-2%]` — track `prev_off` in the DP state
    instead of `price_off_avg`. Status: `WONT` (2026-10-01: measured the gap it
    would fix — collapsed-mean vs true-context price differs by 0.03b/match
    (total ~300-500B on text, ~6B on rep). Ceiling far below any criterion; no
    build. The order-1 offset context carries almost no signal beyond magnitude).
25. **Optimal parsing for Balanced** `[R +2-3%, S cost]` — run DP at Balanced effort
    with fewer candidates; measure time/ratio vs lazy. Status: `DOING` (level-gated:
    optimal at level ≥ 4, lazy below).
26. **Bidirectional DP** `[R +0.5-1%]` — forward-backward pass to fix horizon effects
    at `DP_BLOCK` boundaries. Status: `WONT` (2026-10-10: single-block DP probe —
    strictly more optimal than bidir could be — moved rep +7 B / text −4 B, pure
    noise. The restart loses nothing: reps carry, crossings are rare. See log).
27. **Learned price corrections** `[R +1-2%]` — calibrate `price_*` against actual rANS
    output sizes offline; store correction table. Status: `WONT` (2026-10-04:
    measured predicted-vs-actual per stream on text/neutron — flag +0.02%, lit
    +0.00%, len +0.01%, off +0.01%, rep +0.08%; total ≈ +0.01% ≈ 30 B. No bias
    to correct; same dead family as idea 32. See log).
28. **Adaptive probe set** `[R +0.5%, S]` — scale `probe_lengths` with remaining length
    and level instead of fixed set. Status: `TODO`.
29. **2-ahead lazy (lazier)** `[R +1-2% on text]` — look two positions ahead; classic
    zstd lazier. Status: `DONE` (2026-09-29: level 3 text −1.3%, beats zstd/3 outright;
    level-0 output byte-identical by construction).
30. **Nice-length early exit per level** `[S]` — skip DP/chain walk once a match exceeds
    the level's nice length. Status: `DONE` (2026-10-04: balanced `48+2*level`,
    −6.4% engine time at +0.12% bytes; fast L0→16 regressed +0.62%, reverted to
    flat 32; neutron bypasses the cutoff so its 128 is untouched).
31. **Block splitting by segment (Brotli-style)** `[R +3-8%]` — choose mode/params per
    segment (text vs binary vs runs) instead of one mode per file. Status: `TODO`
    (2026-09-30: pieces show 2x ratio spread = real heterogeneity, BUT cold pieces
    total 373K vs 221K (history loss dominates) and per-window models lose on E4
    table arithmetic (+18KB vs hoped −10KB). Needs content-adaptive 2–3 segments +
    segmenter; no longer a quick build).
32. **Fractional-bit DP with real rANS prices** `[R +0.5%]` — price with the exact
    built tables (post-estimate) rather than `-log2` estimates. Status: `WONT`
    (2026-09-30 audit: DP already prices with the exact encode tables at exact
    −log2; residual is rANS quantization noise ~0.1-0.3%. The real DP pricing
    gap is ctx-collapse (idea 24), not calibration).
33. **Price short matches vs literals in greedy choice** `[R +0.5-1%]` — longest-wins
    takes len-4..7 matches that cost more bits than the literals they replace
    (M2 post-mortem: +16B text from extra short takes). Skip a short match when
    its estimated cost exceeds the literal run. Status: `DONE` (2026-09-29:
    −130 B total across corpora, directionally right everywhere; narrow scope —
    only short NEW takes).

---

## D. LDM — long distance matching (33–38)

33. **LDM below 8 MiB (adaptive threshold)** `[R +1-5% on mid-size repetitive]` —
    enable when the estimator sees long-range structure, not by size alone.
    Status: `TODO`.
34. **Backward match extension for LDM** `[R +1-2%]` — extend LDM hits backward to the
    true start (currently forward-only). Status: `TODO`.
35. **Multi-grid LDM (several steps)** `[R +1%]` — 2–3 step grids catch periods the
    single grid aliases. Status: `TODO`.
36. **LDM with offset-shifted keys** `[R +1-2%]` — same idea as #13 for the LDM table.
    Status: `TODO`.
37. **Content-defined LDM anchors (Rabin)** `[R +2-4% on big files]` — anchor the LDM
    table on content fingerprints instead of a fixed grid; robust to insertions.
    Status: `TODO`.
38. **LDM hit coalescing** `[R +0.5%]` — merge adjacent LDM hits into one token.
    Status: `TODO`.

---

## E. Dictionaries (39–46)

39. **Real COVER trainer (suffix-array)** `[R +5-10% with dict]` — proper COVER with
    segment-growth accounting instead of greedy n-gram packing. Status: `DOING`
    (2026-10-10: tf-proxy tried and REVERTED — burst overfit; majority-fresh
    gate KEPT — retrained 128K dict −2.5% on text/balanced; shipped as built-in
    id 4 `rust`, auto-selects on text. Full suffix-array pass still open.
    See log).
40. **Per-content-type dictionaries** `[R]` — ship `code`, `prose`, `binary`, `csv`
    dicts; router picks by content type. Status: `PARTIAL` (2026-10-01: 128 KiB
    `code` dict (id 3, `_dictsrc/text`-trained) shipped and registered; router
    integration still open — selection is by trial (#41), not by route).
41. **Auto-dictionary selection** `[R +2-5%]` — compress a sample with each dict, keep
    the best, record the id. Status: `DONE` (2026-10-01: `select_dict` trials the
    64KB prefix with {none,1,2,3} under identical opts, strict-< wins, ties→none;
    `--dict auto`; unit tests lock none-on-zeros + dict-on-dict-only-redundancy.
    Carries C10 — see BENCHMARKS).
42. **Dictionary slicing per chunk** `[S]` — use only the relevant dict slice per chunk
    (smaller hash tables). Status: `TODO`.
43. **Dictionary Prime for offset/length models** `[R +0.5%]` — like #1 but for
    offset/length histograms (common distances in dict-attached data). Status: `TODO`.
44. **Dictionary diffs (delta vs built-in)** `[Q]` — ship 1 KiB diffs instead of
    64 KiB custom dicts. Status: `TODO`.
45. **Word-level dictionary tokens** `[R +2-4% on text]` - multi-byte common words as
    single symbols in a text mode. Status: `DONE` (2026-10-30: `Filter::WordDict`
    trains a per-chunk word table carried in the filter header; 1 MiB training/trial
    sample for speed. Full corpus **27,939,313 B (-53,098 / -0.190 %)**,
    enwik8 **-41,632 (-1.50 %)**, dictsrc -8,113, sourcetree -2,409, json -5,598;
    no regressions. 2 MiB sample was -56,727 but ~7 s slower full-corpus encode).
46. **Dictionary training from the file itself (self-dict)** `[R +5-15% on big files]`
    — first megabytes train a dict applied to the rest (zstd-style dictionary
    compression / Brotli custom dict). Status: `TODO`.

---

## F. Prefilters & transforms (47–54)

47. **BWT for text chunks** `[R +5-10% on text]` — Burrows-Wheeler + MTF + move-to-front
    RLE before LZ; classic text win. Status: `WONT` (2026-09-30: measured literals
    are only 5.8–6.9% of text bytes — 93%+ are matches. BWT clusters literals for
    entropy coders but DESTROYS the matches LZ lives on; our literals are already
    order-1/class-modeled. SA build would also cost the speed criterion. The +5-10%
    estimate assumed an entropy-coder backend we don't have).
48. **Generalized stride delta** `[R]` — audio has it; extend stride detection to any
    smooth data (sensors, telemetry). Status: `TODO`.
49. **x86/ARM branch-call-jump (BCJ) filter** `[R +5-15% on executables]` — convert
    relative addresses to absolute pre-compression (like xz BCJ). Status: `TODO`.
50. **Word-tokenizing text transform** `[R +3-6% on prose]` — split words/punctuation
    into separate streams with their own models. Status: `WONT` (2026-10-10:
    token-substitution variant built and REVERTED (+8–13%); as-written
    stream-split variant collapses on inspection — splitting by CURRENT-byte
    class is unknowable pre-decode without selector bits (~1 bit/lit kills
    it), and splitting by PREV-byte class is idea 81, already shipped. No
    third mechanism exists. See log).
51. **RLE prefilter for runs** `[R +2-5% on runs]` — collapse long runs pre-LZ.
    Status: `TODO`.
52. **Bit-plane separation for media** `[R on images/audio]` — separate MSB/LSB planes;
    MSBs compress far better alone. Status: `TODO`.
53. **Palette detection for images** `[R on indexed images]` — detect <=256 colors,
    map to indices, compress the palette + index stream. Status: `TODO`.
54. **PNG-style row filters for 2D data** `[R on images]` — Sub/Up/Average/Paeth
    predictors per row, best-filter-chosen. Status: `TODO`.

---

## G. Format & container (55–60)

55. **Cross-chunk (linked) blocks option** `[R +1-2%]` — allow matches across chunk
    boundaries (serial decode for those chunks only). Status: `TODO`.
56. **Shared model tables across chunks** `[R +0.5-1% on small files]` — amortize table
    cost when chunks are homogeneous. Status: `TODO`.
57. **Delta-coded chunk table** `[R tiny, Q]` — smaller headers on many-chunk files.
    Status: `TODO`.
58. **Seekable index (sample positions)** `[Q]` — periodic sync points for random
    access without full decode. Status: `TODO`.
59. **Streaming mode (unknown size)** `[Q]` — emit chunks without knowing total size;
    patch header at end. Status: `TODO`.
60. **Extended repeat slots (8 reps)** `[R +0.5%]` — 8 repeat offsets for highly
    periodic data. Status: `WONT` (2026-10-01: measured slot usage — balanced rep
    99.6% slot 0 (slots 1-3 total 154 hits), balanced text 75% slot 0. Greedy has
    no appetite beyond 4 slots; neutron uses 2-3 deeply but a v5+ flag-alphabet +
    Reps widening for its sake alone fails cost/benefit against a version bump).

---

## H. Speed & parallelism (61–65)

61. **Parallel match finder (sharded tables)** `[S 2-4x compress]` — shard hash tables
    by hash prefix across threads within a chunk. Status: `WONT` (2026-10-11:
    S1 windows already ARE the deterministic sharding (spans partition work,
    same threads → same bytes); cross-thread table sharing breaks determinism
    (lookup timing races), and the sharable redundancy is ~10% (7×64 KB tails,
    dict primes) while the per-position loop is serial-dependent. Micro-slices
    measured dead too (covered-insert skip: +5% text AND slower; second hash:
    ~2× slower). See log).
62. **Zero-copy pipeline** `[S]` — slice-based buffers, no `concat`/copy between
    stages. Status: `TODO`.
63. **Parse+encode pipelining** `[S]` — overlap DP parse of block N+1 with rANS encode
    of block N. Status: `TODO`.
64. **Tiny-input fast path (fixed tables)** `[S]` — skip model estimation under ~4 KiB;
    use fixed tables. Status: `TODO`.
65. **PGO + LTO release builds** `[S 10-20%]` — profile-guided optimization on the
    benchmark corpus. Status: `DONE` (2026-10-11: `scripts/pgo.ps1` + committed
    `bench/pgo/merged.profdata` (17 profiles); medians — C7 2.76×→**2.26× GREEN**,
    C6-rep 2.64→2.50, C6-text 1.93→1.52; bytes identical everywhere, 148+6
    green. `Cargo.toml` untouched — RUSTFLAGS-driven, default builds stay
    reproducible).

---

## I. New ideas (71+)

71. **Extended direct length codes (v3 ladder)** `[R +0.2% text, +25-36% repetitive]` —
    code `3..=66` directly (64 codes) + 7 slots tiling `67..=273` (chunk v3, v1/v2
    ladder preserved for decode). A length-50 match paid 5 raw extra bits on every
    occurrence (~51K such matches on repetitive ≈ 32KB). Status: `DONE`
    (2026-09-29/30: fast rep −33.8%, balanced rep −25.2%, neutron rep −36.1%;
    balanced repetitive now 1.93x zstd/3, meeting the ≤2x criterion; text −27–63B).
72. **Match-length `-v` diagnostics** `[Q]` — `match_len_sum`/`match_len_over64` in
    `Stats`, merged across chunks, printed as mean length + share over 64B. What
    found the idea-71 mechanism (zero matches over 64B anywhere). Status: `DONE`.
73. **Stack-buffer candidates + 8B rep compare** `[S +21%]` — `[Match; 32]`/`[u32; 32]`
    stack buffers in `candidates()` (heap fallback on overflow), 8-byte
    `read_unaligned`+XOR/`trailing_zeros` in `rep_lengths()`. Status: `DONE`
    (2026-09-30: +21% text balanced A/B, byte-identical outputs, ratios unchanged).
74. **Offset delta coding ("same as prev_off" symbol)** `[R]` — 225th offset symbol
    for delta=0, per-chunk gate. Status: `REVERTED` (2026-09-30: neutral benches
    ±1B, DP pricers never wired for the new symbol — dead `off_alphabet` /
    `price_off_same` warnings — plus an undocumented `lazy_ahead` change bundled
    in. Dropped via rebase; may return with exact pricing).
75. **Homogeneity-guided estimate depth** `[S]` — classify 64KB prefix
    (homogeneous/heterogeneous/mixed), estimate depth 1/2/3-4. Status: `WONT`
    (2026-09-30: 1.5-pass cut the estimate 30ms→2ms; the bottleneck this targeted
    no longer exists).
76. **Even-sampled histogram estimation** `[S]` — ~512KB even sample for >1MiB
    chunks instead of full estimate parse. Status: `REVERTED uncommitted`
    (2026-09-30: third variant of a twice-reverted class; b1/b2 read after the
    position advance — contexts of the wrong token — and no measured win).
77. **1.5-pass greedy encode** `[S 1.8x, R +0.1%]` — provisional prices from a 64KB
    prefix estimate guide only the idea-33 gate; ONE full parse collects the exact
    histogram the encoder builds models from. DP modes keep two-pass (optimality
    needs exact prices). Status: `DONE` (2026-09-30: text balanced 62→33ms,
    −246B; rep −119B; neutron untouched; deterministic).
78. **Allocation-free best_match + parse-phase timers** `[S]` — `best_match` tracks
    the inline max (longest; ties to smaller offset) instead of
    `candidates(pos,1)`+sort+Vec; equivalence test sweeps periodic/random inputs
    × two configs at every position. `IMPLODE_PARSE_PROFILE` prints per-phase
    loop breakdown (adv/rep/walk/choice/lazy/consume). Status: `DONE` (2026-09-30: walk
    37→19.5ms profiled, ratios byte-identical).
79. **Fast-mode package: gate off, prefix off, depth 2, greedy push** `[S +25%, R mixed]` —
    idea-33 gate off in fast (saves pricing loops, +60-74B); prefix estimate
    skipped (fast ignores prices — pure waste); depth 1→2 (longer matches skip
    more bytes: text −5% AND faster); `push_new_greedy` skips the redundant
    re-verify (debug tripwire). Status: `DONE` (2026-09-30: fast text
    257171→244398 at median 1.93x zstd/3 (range 1.86–2.32, 4 runs) — speed
    criterion MET; fast rep +14% to 1.52x, still within ≤2x).
80. **Coverage-aware rep priority** `[R −13% repetitive]` — when a longer far New
    beats a long rep, take the rep iff prices exist (excludes fast/estimate/DP
    structurally), rep ≥ 16, trailing match history rep-dense (≥12/16, literals
    skipped), and rep outright cheaper in bits. The disciplined version of the
    reverted idea-18 flip. Status: `DONE` (2026-09-30: balanced rep
    72225→62799 (−13.05%), text −130B, all other cells identical; deterministic).
81. **Class-partitioned literal contexts (chunk v4)** `[R −2.6KB net]` — top bits
    of an 8-class character LUT (space/nl/lower/upper/digit/punct/print/other)
    replace raw byte top bits at the same table counts; no wire cost except the
    version bump (ctx index selects tables — legacy frozen for ≤v3 decode,
    golden-anchored). Status: `DONE` (2026-09-30: neutron text −1.3%, balanced
    text −0.5%, balanced rep −0.4%, neutron rep +2.7% logged tradeoff; 131 green).
82. **Fixed-width numbers prefilter (chunk v5)** `[R −52% repetitive]` — left-pad
    ASCII digit runs with spaces to uniform width (0xFF marker, 0xFF00 escape),
    aligning line-numbered data to constant stride so all lines match at one
    repeat distance. Gate: digit-frac ≥ 2% + avg run ≥ 2 (sampled), width from
    full-slice max run. Status: `DONE` (2026-10-01: rep fast −45%, balanced
    −52%, neutron −28%; text/incomp identical; 138+5 green. Follow-up: neutron
    trails balanced on filtered data — estimate gating? DONE as idea 83.)
83. **Filtered estimate depth (neutron)** `[R −38% neutron-rep]` — two-pass estimate
    runs at depth 2 (not 6) when a prefilter is active: deep walks find long far
    matches that spread length/offset models, while the gated real parse takes
    cheap near ones. Unfiltered behavior byte-identical by construction (gate).
    Status: `DONE` (2026-10-01: neutron rep 52,705→32,418; text/incomp/fast/
    balanced (L0+L9) identical; 138+5 green).
84. **Pad-then-transpose line filter (chunk v6)** `[R −66% repetitive]` — pad
    digit runs (idea 82), then matrix-transpose the uniform `\n`-terminated
    rows: slow-varying digit columns become long constant runs, static text
    scatters into constant columns. Tag 3 (width/stride/head), strict fallible
    undo, transpose-first gate with numbers fallback. Status: `DONE`
    (2026-10-11: rep 29,859→10,146 balanced (−66%, beats xz −6 21,988);
    text/incomp byte-identical; required an S1 rep-composition repair below;
    148+6 green. Follow-up: padded-cache carried in the variant (Arc) so the
    encoder never pads twice — −20–25% rep engine time, byte-identical.)
85. **Windowed-rep repair (S1 correctness)** — window-local rep tokens are
    only valid against global decoder state by slot-0 convergence luck;
    transposed periodic content breaks it (silent corruption ≥512 KB,
    windowed only). Repair pass rewrites mismatching reps as explicit matches
    (always valid, deterministic, linear). Status: `DONE` (2026-10-11: fixed
    the transpose corruption; byte-neutral on old corpora by construction;
    pinned by `windowed_parse_replays_through_global_rep_state`).
86. **Huffman literals (chunk v8)** `[S decode, C8; R, C3/C5]` — table-lookup literal
    decode instead of the rANS state machine. **SHIPPED as chunk v8**: per-context
    canonical Huffman codecs built from the exact literal counts, length-limited to 16
    bits (validated balanced fallback), with a 64-bit refill reader. The encoder builds
    both the rANS and Huffman literal streams and keeps Huffman only when the *total*
    (stream + tables) is smaller, so it can never enlarge a chunk. Measured: text
    balanced 0.1220→0.1216 (−0.33%), neutron 0.1126→0.1120 (−0.5%), repetitive
    balanced 0.0008→0.0007 (2386→2073 B); decode neutral (~207 MB/s, literal decode is
    not the sole cost — the flag stream (one rANS symbol per sequence) dominates).
    Golden `v8balanced_rep.vdx` anchors it; 156 lib + 8 golden green both profiles.
    Next for C8: Huffman the flag stream (highest symbol count, 171k/chunk) and offsets.
87. **Extra-bits entropy probe → modeled extra bits (chunk v7)** `[R, C3/C5-text]` —
    the raw `bits` stream is **48,575 B = 24% of text/neutron (204,211 B)**: ~20.7 KB
    offset low nibbles (near-uniform, floor) + offset-slot and length-slot extra bits.
    Probe before building; only ship v7 if the measured net win justifies the bump.
    **Probe (encoder-only stats, zero wire risk — extend idea 72 like #68):**
    in `collect_len`/`collect_off` (`pipeline/generic.rs`) accumulate per category —
    (A) offset low nibble `0..15`, raw `OFF_LOW_BITS`; (B) offset slot extra grouped
    by `code`, raw `off_extra_bits(code)`; (C) length slot extra grouped by `code`,
    raw `len_extra_bits(code)`. Each bucket: occurrences, raw bits, value histogram.
    Print under `-v`: per category `{occ, raw_bits, entropy_bits, gap_bits,
    gap_bytes}` where entropy = Σ_codes Σ_v −n·log2(n/N).
    **Run:** `implode compress bench/corpus/text/all.bin -m neutron -v --no-verify` (and
    `-m balanced`; repetitive for regression sanity). Log the numbers in BENCHMARKS.
    **Go/no-go:** max recoverable = Σ gap_bytes; net = gap − table/stream overhead
    (~tens–hundreds of B/chunk). BUILD v7 only if net ≥ 0.5% of chunk output
    (≥ ~1,000 B on text/neutron) AND some category's entropy is ≥10% below its raw
    width; else WONT with the measured cap. Expect category A ≈ 4.0 bits (exclude).
    **If build:** v7 chunk, extra bits as rANS symbol streams (one per category or
    context), legacy raw path frozen for ≤v6 decode, golden pair, dual-decoder tests.
    Status: `DONE` (2026-10-11: shipped as v7 LADDER (not streams) — direct
    227..273 (codes 70..116), v3 frozen; rep −74–76%, text ≈ −0.8% ≈ probe;
    off-slot extras stay raw (diffuse). 149+7 green).
88. **Next representation for Hadron / post-LZ model** `[R +?]` - Hadron's own
    level and Q3 dials are exhausted: level 9 gained only 0.08% on enwik8, while
    the 20%-under-zstd-22 target needs another **11.1%** (27.93 MB -> 24.83 MB).
    Shared/warm literal state was measured and failed (+5.55% with 2 MiB blocks,
    727 s encode, filtered-file decode failure); deferred cross-block matches
    recovered ~0%. This is not another tuning item; it is a new representation.
    Candidate order, each gated by a measured Hadron A/B:
    1. **Self-dictionary / file-trained prefix** (#46): use the first N MiB as a
       dictionary for the rest; target long-range text/exe redundancy without a
       new entropy model.
    2. **BCJ / stride / record transforms** (#48-49): recover executable and
       telemetry layouts LZ cannot see.
    3. **New literal/offset representation**: only if 1-2 leave >5% gap; do not
       retry order-2, context mixing, static FSE/Huffman, or warm model state.
    Status: `TODO` (2026-10-30). Gate: Hadron must reach <=24,828,284 B on the
    22-file corpus with a direct xz -9e comparison, or report the measured ceiling.
---

## I. Correctness, testing & UX (66–70)

66. **Proptest fuzz suite (round-trip properties)** `[Q]` — property tests: random
    inputs round-trip in every mode/level/dict/filter combination. Status: `TODO`.
67. **Differential fuzzing vs zstd** `[Q]` — same input, compare *decoded bytes*
    (not ratios) under mutation. Status: `TODO`.
68. **`implode doctor`** `[Q]` — per-chunk cost breakdown (flag/lit/len/off bits) +
    diagnosis ("offset-heavy: try ..."). Guides all future work. Status: `TODO`.
69. **Auto mode selection** `[Q]` — sample the input, pick mode/level/dict
    automatically. Status: `TODO`.
70. **WASM decompression target** `[Q]` - browser-side `.vdx` decode. Status: `DONE`
    (2026-11-13: raw `wasm32-unknown-unknown` decoder in `browser/wasm`, 594 KB after
    the stripped `wasm-release` profile; browser lab and service worker fetch Photon
    payloads and decode them client-side).

---

## Log

| Date | Item | Result |
|------|------|--------|
| 2026-09-28 | #1 dictionary-primed literal histograms | DONE. Encoder-only (models ride the stream). Unit test proves direction; MB-scale bench neutral as predicted (4K counts vs MBs of input). Payoff is small inputs + unseen contexts. |
| 2026-09-28 | Dead-dictionary bugfix (prime tables; unblocks D3/D8) | DONE. `prime_dictionary()` was never called → zero dict matches ever. Enabling it exposed 2 latent decoder bugs (empty-stream `RansDecoder::new`, dict-floor bound), both fixed. Text+dict1: 224,262→219,335 B (−2.2%), **beats zstd/3 (223,817)**. |
| 2026-09-28 | M6 32B compare + P8 nice-length exit | DONE. Both exact-or-bounded, ratio-neutral by construction (M6) / measured +0.2% text, byte-identical repetitive (P8). Balanced text 107→100 ms (~7%). Small wins; the estimate/parse structure dominates. |
| 2026-09-28 | Sampled (256 KiB) histogram estimation | REVERTED. 6x faster estimate but +2% text / +13% repetitive: prefix of periodic data misprices the rest. Returns only behind SET1 homogeneity detection. |
| 2026-09-28 | S1 windowed parallel greedy parse | DONE. ≤8 windows of ≥256 KiB (64 KiB aligned) for single-chunk inputs ≥512 KiB; 64 KiB read-only history tail per window; LDM off in workers; rep state resets (decoder-scoped, irreducible). Balanced text 100→56 ms (~1.8x), ratio +0.2%; fast/repetitive −5.8% (window + history discovery, NOT models — verified by revert below); balanced/repetitive +1.3% (boundary cost). Suite 2.0 s. |
| 2026-09-29 | S5 true PGO | DONE. `-Cprofile-generate` → corpus×modes+decode training (9/10 profiles merged, 1 corrupt run excluded) → `-Cprofile-use` rebuild. Ratios byte-identical; text ~15–25% faster normalized in-run (4.6→3.4x, 6.2→4.8x vs zstd/3). RUSTFLAGS-driven (no Cargo.toml change); recipe in BENCHMARKS.md. Default builds stay non-PGO. |
| 2026-09-28 | M1 offset-shifted keys | REVERTED. Built fully (matcher API + greedy integration + 2 tests, 126 green) but effect was chaotic reps-perturbation noise (±2%, sign flips across modes), not mechanism: gain formula was bit-blind (diverted cheap reps to far NEW matches) and table perturbation amplified through rep feedback. Attribution correction: fast/rep −5.8% persists WITHOUT M1 — it belongs to S1 windows+history. May return as DP edges (#23) where pricing is exact. |
| 2026-09-28 | E1+E2 interleaved rANS | REVERTED per prompt rule (no help → revert). Lane-blob striping measured −10% decode A/B/A/B (dispatch overhead > ILP gain; flag-batch experiment ≈ 0). Estimator kept exact+serial (nice MAX, threads 1): windowed/P8-cut estimates skewed models (+5% neutron). Untried alternative: shared-renorm-stream interleave (zstd-style). |
| 2026-09-28 | #25 optimal parsing for Balanced (level ≥ 4) | DONE. Text 224,262→207,176 B (+7.6%, beats Neutron-0, approaches zstd/9) for 107 ms→2.5 s. Periodic REGRESSES 95,427→102,744 (−7.6%): DP rep-approximation + probe set lose to lazy there; use level ≤3 for periodic. Same turn also REMOVED `BtMatchFinder` (see BENCHMARKS post-mortem). |
| 2026-09-29 | M2 multi-length keys (4B head-only table) | REVERTED via stash-drop (zero diff). Mechanism proven by unit test, but end-to-end +16B text / +59–149B repetitive: short takes (len 4–7) lose vs well-modeled literals, and longest-wins can't see that. Lesson → new idea 33 (price shorts vs literals in greedy choice). |
| 2026-09-29 | P7 2-ahead lazy (lazier) | DONE. Stepped lookahead honoring lazy_ahead (moved 2-ahead to level ≥ 3; ≥4 is optimal anyway). Level-0 byte-identical (strong check). Level 3: text −1.3% beating zstd/3, repetitive +0.5%. |
| 2026-09-29 | Idea 8 offset ctx by length (v3 14-row split) | REVERTED. Fully built (hist/encode/decode/gate/tests, 127 green incl. new off_ctx2 test) but all-worse: neutron rep +9.3% (80390->87863), text +0.15-0.26% all modes. 7 extra 224-symbol tables cost more than the split saves. Reverted to v2; baseline reproduces exactly. |
| 2026-09-29 | E4 order-2 contexts | MACHINERY KEPT, DEFAULT REVERTED. 6-bit default +5.6% text (48 extra tables ≈ 244 B each). Exact buf-derived b1/b2 plumbing kept: fixed clamp divergence (−690/−67/−416 B). Re-enable behind E10. |
| 2026-09-29/30 | Idea 71 v3 length ladder + match-length stats | DONE. 64 direct codes (3..66) + 7 slots; v1/v2 ladder frozen for decode; `-v` mean/over64 diagnostics. Rep −25–36% all modes (balanced 96,699→72,346, now 1.93x zstd/3 — ≤2x criterion MET); text −27–63B; 128 green incl. v1 golden + ladder tests. |
| 2026-09-30 | Stack-buffer candidates + 8B rep compare | DONE. Other session's code, M1v2 smuggle removed. A/B worktree-verified: +21% text balanced (22.1→26.7 MB/s), byte-identical outputs, ratios unchanged. |
| 2026-09-30 | M1v2 offset-shifted keys + bit pricing | REVERTED (never committed as such; found bundled in speedup commit). Analysis stands: 3.7x worse repetitive — shifted-vs-primary *cost* compared without matching *coverage*. Greedy M1 closed; DP-edges variant (#23) still open. |
| 2026-09-30 | v4 offset delta coding | REVERTED via rebase-drop. Neutral benches (±1B), DP pricers never wired (dead-code warnings), undocumented lazy_ahead change bundled. Chunk version stays 3. |
| 2026-09-30 | Even-sampled histogram estimation | REVERTED uncommitted (stash-dropped). Third variant of twice-reverted class; b1/b2-after-advance bug; no measured win. Estimate stays exact+serial. |
| 2026-09-30 | Idea 77 1.5-pass greedy encode | DONE. Prefix-provisional prices + single full parse with inline exact hist. Text balanced 62→33ms (−246B), rep −119B, fast −13B, neutron byte-identical (DP path untouched). Deterministic across runs. 128 green. |
| 2026-09-30 | Idea 78 allocation-free best_match | DONE. Inline max, equivalence test, parse-profile timers kept. Walk 37→19.5ms profiled; all bytes identical. 129 green. |
| 2026-09-30 | Idea 79 fast-mode package | DONE. Gate off, prefix skip, depth 2, greedy push. Fast text −5% at 1.93x median (criterion MET); rep +14% to 1.52x (within budget). 129 green. |
| 2026-09-30 | Idea 80 coverage-aware rep priority | DONE. rep_best + density/price gates. Balanced rep −13.05%, text −130B, rest identical. 129 green. |
| 2026-09-30 | Idea 81 class literal contexts (v4) | DONE. 8-class LUT, legacy gate, golden green. Net −2.6KB (neutron text −1.3%). 131 green. |
| 2026-09-30 | v2/v3/v4 golden anchors (C1) | DONE. Fixture + worktree-built old encoders + verify-on v4. Ablation-era v4 correctly rejected, regenerated. 130 lib + 4 golden green release AND debug. |
| 2026-10-01 | Idea 23 k-best/turbo (WONT with proof) | Pollution real (tripwires+traces), refinements never fire on rep/text, −91B seed-only. Full revert, §1 bytes exact. |
| 2026-10-01 | Idea 24 order-1 offset pricing (WONT measured) | Gap 0.03b/match, ceiling ~500B. No build. |
| 2026-10-01 | C10 dict path (ideas 40-partial/41) | DONE. 128 KiB code dict + trial auto-select. Neutron text −3.40%, rest unregressed. 132 green. |
| 2026-10-01 | Idea 82 numbers prefilter (chunk v5) | DONE. Marker pad + gate + strict undo + v5 golden. Rep fast -45%, balanced -52%, neutron -28%. 138+5 green. |
| 2026-10-27 | Filter selection at trial level | DONE. `encode_chunk` had ignored its level, so Balanced L4 trials were DP encodes. L0 trials: T1 L4 241.7 → 180.4 s, bytes identical. 224 green. |
| 2026-10-27 | Q2-gated Q3 refit | DONE. Re-encode same sequences under self-built models; reparse only when Q2 ≥0.04 %. T1 L4 180.4 → 130.3 s (+0.104 % bytes); Q3-on sizes kept on linux/ghcn/apache. Block-selective DP measured uniform → not built. 224 green. |
| 2026-10-27 | Windowed parallel DP + one-chunk planner | DONE. `parse_optimal_range` per window, `repair_window_reps`, final encode keeps its threads, `ONE_CHUNK_MAX=32M`. T1 L4 122.9 → 44.1 s (+278 B): first equal-time win vs zstd (-19 6.8 % bigger, -22 6.7 % bigger and 25 % slower). 226 green. |
| 2026-10-28 | Single-chunk decode metadata pipe | DONE. One chunk counted as all CPUs, so the pipe gate failed; streaming decoder also hardcoded false. One chunk = 1 worker + producer, ≥1 MiB: enwik8 1.61×, owid 1.23×, apache 1.09×; no ratio change. 226 green. |
| 2026-10-28 | Static literal coder pricing | WONT for v18. Forced Huffman/rANS on dense streams: enwik8 +10.7 %/+4.2 % bytes for 1.2-1.4× decode; CSV +2.7 % for 1.4×, still 4× behind zstd. `IMPLODE_LIT_STATIC` kept as a probe. |
| 2026-10-28 | Content-aware chunking for decode | NOT DEFAULT. 8 chunks: logs 335 MB/s (beats zstd) for +2.8 %, CSV 111 MB/s for +2.9 %. `android.log` loses +53 % (long-range matches) and fails the size gate; C2 also forbids the CSV default cost. `--max-speed -jN` is the opt-in. |
| 2026-10-28 | Adaptive literal model depth | WONT. class/mix cost +3.0 %/+0.72 % (text, no decode gain) and +2.3 %/+0.88 % (CSV, 1.36×/1.20×, still 4-5× behind zstd). mix3 stays. `IMPLODE_LIT_ADAPT` is a probe. |
| 2026-10-28 | Balanced literal context 4 bits | DONE. 3 → 4 bits: −25,151 B on T1 (−0.24 %), every file improved; enwik8 −5,691 B. +1-4 % encode, decode neutral. Field is per-chunk, no wire bump. 226 green. |
| 2026-10-28 | Tar-split filter | WONT. Header/data split on sourcetree: L0 trial −16 B (99.99 %). Headers already stride-match, data already contiguous; +5.5 % is the entropy coder. Code/v18 reverted. |
| 2026-10-28 | Matched-context rANS v18 | WONT in this shape. 2*n_ctx static tables: literal stream +12-24 % vs mix3, forced round-trip failed. Adaptive bit modelling, not context split, is doing the work. Reverted. |
| 2026-10-28 | v18 adaptive length/offset context | DONE. Offset 14 rows (prev offset × current len class), length 2 rows (prev len class). Per-chunk trial picks flat v17 or ctx v18. T1 −9,960 B; owid −5,472, apache −618; enwik8 flat unchanged. 227 green, v18 golden added. |
| 2026-10-28 | v19 three-class + small-chunk trials | DONE. Combined length+offset trial; v19 3 classes (short/med/long); ≤512 KiB chunks trial lit_ctx 4/6/8 and class/mix/mix3. T1 10,433,144 (−3,820 from v18); notepad −2,114. 228 green, v19 golden. |
| 2026-10-28 | 12 parse windows | DONE. `PARALLEL_WINDOW_MAX` 8→12: T1 10,432,767 B (−377) and 51.9→46.3 s (−10.8 %). Small machines keep `threads.min(12)`. 228 green. |
| 2026-10-29 | tANS/FSE literal prototype | STARTED. Backend 5/v20, per-context tables, env-forced. enwik8 +3.6 % bytes for 1.20× decode; owid +2.3 % for 1.53×. Not default; needs better contexts/updates. v20 golden + tests. |
| 2026-10-29 | FSE blocks/contexts/trial/logs | DONE (negative). v21 block tables: best 16 ctx still +4.0 % enwik8/+2.1 % owid, slower decode. Trial never picks FSE. Logs +2.3-3.6 % for ≤1.1×. No decode mode; adaptive table updates are the next real design. 233 green. |
| 2026-10-29 | Oracle study / portfolio ML selector | DONE (no ML). 22-file grid: default L4, L4+auto dict, L6, L9 ≤12 MiB, Max L2 ≤8 MiB. Size oracle 29,165,548 (−0.33 %), time-aware 29,199,803 (−0.21 %), below the 0.5 % bar. Best cells were mostly slower levels (ghcn L9 −3.08 %, dictsrc auto −2.42 %), so no selector. |
| 2026-10-29 | Full SCORECARD re-baseline (22 files) | SUPERSEDED by the entry after the two loss fixes: 29,262,062 B vs z19 31,184,456 (−6.16 %) / z22 31,035,355 (−5.71 %); 149.4 s vs 167.3/298.5. Logs −14.4 %, CSV −10.5 %, exe −4.8 %, text +1.4 %; appliances +11.0 % and hdfs +17.1 % were the worst losses. |
| 2026-10-29 | Wide-prefix target confirmation | DONE. hdfs selected PrefixTranspose width 48 on the L0/L3 sample but L4 lost 20,117 B vs no filter. Wide prefixes (>32) now confirm on 128 KiB at the target level; hdfs 979,247 → 959,130 (−2.05 %), T1 bytes unchanged. Narrow 16/24/32 prefixes skip confirmation. |
| 2026-10-29 | Quoted-CSV transpose | DONE. `appliances-energy.csv` is fully quoted, so the CSV gate rejected it. Now accepts simple `"..."` fields (no embedded comma/escaped quote, CRLF ok) and rejects mixed/embedded-comma rows. Appliances 1,388,299 → 952,896 B (−31.4 %, now −23.8 % vs z22). Round-trip SHA-verified; 234 tests green. |
| 2026-10-29 | Full SCORECARD after loss fixes | DONE. 28,806,542 B vs z19 31,184,456 (−7.63 %) / z22 31,035,355 (−7.18 %); 165.7 s vs 180.3/353.0 same-run. Remaining: hdfs +14.9 %, sourcetree +5.3 %, dictsrc +4.3 %, small text/json/fixed <2 %. |
| 2026-10-29 | hdfs narrow-prefix fallback | DONE. Wide PrefixTranspose width 48 rejected, then sweep 14-22 at target level picks PrefixSplit 17. hdfs 979,247 → 791,647 B (−19.2 %), now −5.2 % vs z22 at 11.1 s vs 14.0 s. |
| 2026-10-29 | ghcn fixed-record depth | DONE. Existing record gate selects depth 44 / nice 64 at L4; ghcn 504,052 → 494,039 B, now −0.1 % vs z22 at 3.2 s vs 9.6 s. Also improved git/linux. |
| 2026-10-29 | v22-24 faster adaptive rate | DONE. Non-FSE chunks write v22/23/24 with `MOVE_BITS=4` (low digit = flat/2/3-class length ctx). Old v1-21 decode at rate 5. T1 10,432,767 → 10,311,165 B. Rate 3 rejected: MixedLitModel3 desync. |
| 2026-10-29 | Balanced L4 literal ctx 8 | DONE. Adaptive literals at L4 use 8 context bits; L0-3 keep 4 (static table cost); <=512 KiB chunks trial 4/6/8. T1 −34,301 B at neutral time. |
| 2026-10-29 | Full SCORECARD after hdfs/ghcn/rate/ctx | SUPERSEDED by depth 128. 28,199,263 B / 110.0 s vs z19 31,184,456 / 180.3 and z22 31,035,355 / 353.0. At that point losses were sourcetree +3.6 %, dictsrc +3.1 %, json +1.0 %, enwik8 +0.1 %, notepad +0.05 %. |
| 2026-10-29 | L4 depth 128 | DONE. All T1 files improve; full corpus 27,997,173 B / 172.4 s vs z19 31,184,456 / 180.3 and z22 31,035,355 / 353.0 (**-10.22 % / -9.79 %**). Notepad and enwik8 now win; hdfs -6.7 %, ghcn win. Higher levels keep the old ladder; GHCN pinned to 44/64 by newline phase. |
| 2026-10-29 | Neutron redesign / mode rename | DONE. Chain finder on optimal DP, L4 search shape, ctx8, L0 filter trials, Q2 all real levels, Q3 gated by Q2. Renamed product tiers: Fast/Balanced/Neutron/Hadron/Photon. Neutron **27,992,411 B / 176.8 s verified** (-10.24 % vs z19, -9.80 % vs z22); Hadron **27,934,141 B / 259.7 s verified** (-10.42 % / -9.99 %). |
| 2026-10-29 | Product mode rename | DONE. Fast / Balanced / Neutron (default) / Hadron / Photon-stream / Photon-browse. Neutron = former Balanced L4 (27,992,411/176.8 s); Hadron = former gated Neutron (27,934,141/259.7 s); Photon profiles use 1 MiB/4 MiB chunks. CLI default is Neutron; `max` aliases Hadron. |
| 2026-10-29 | Tune Fast + Balanced | PARTIAL. Balanced **30,035,295 B / 26.3 s** beats zstd -15 (34,581,457/26.2) at equal time. Fast **35,412,292 B / 11.2 s** beats zstd -9 on size (35,704,991) but is 3.3x slower; zstd -12 (35,097,845/7.5 s) dominates it. Fast needs encoder speed work. |
| TODO | Fast speed project | Fast currently beats zstd -9 on aggregate size (35,412,292 vs 35,704,991) but is 3.3x slower; zstd -12 dominates it at equal time. Needs encoder-speed work (parse/entropy/parallel encode), not another level. Parked per user. |
| 2026-10-30 | Photon core + competitors | DONE. `photon-stream` 3 MiB high-model: 29,371,116 B, 1.2 s decode/range, ~70 ms enwik8 range. `photon-browse` 4 MiB: **28,833,933/384.6 s**, 1.3 s decode, 1.4 s range. Browse is smaller than xz -9e (28,878,252) and Brotli 11 (29,558,676); both profiles out-decode xz. Harness + API probes committed. |
| TODO | Hadron 20% + Fast speed | Push Hadron from -9.99% to -20% under z22 and compare xz -9e. Fast remains parked pending encoder-speed work. |
| TODO | Next representation (#88) | Hadron Q3/level is capped (L9 -0.08% on enwik8); shared/warm state failed. Start with self-dictionary, then BCJ/stride, then a new literal/offset model. Gate: <=24,828,284 B with xz -9e comparison. |
| 2026-11-13 | Photon browser pipeline | DONE. Raw WASM decoder and service-worker demo decode Photon payloads client-side. Browser lab scans the local Voidex website, precompresses 44 HTML/CSS/JS/JSON/SVG/text assets with Photon (images/fonts served verbatim), and compares to Brotli 11. Headless Chrome: Photon 485.6 KB / 168 ms (93 fetch + 76 WASM decode) vs Brotli 448.8 KB / 107 ms native; decoder load 7 ms warm. WASM is 573 KB (down from 2.36 MB via stripped wasm-release + `opt-level=s`); compact container + `--no-metadata` cut small-file headers. Site pack (`PHT1`, type-grouped): CM **414.1 KB**, photon **444.7 KB**, brotli **426.1 KB**, per-asset brotli **448.8 KB**; CM beats Brotli by 12 KiB but WASM decode is ~1.7 s cold; worker cache handles repeats. Shared dictionaries 1-32 KiB were measured; the 32 KiB pack was 470.9 KiB / 49 ms and the total still lost, so all were rejected. CM wins absolute pack size (414.1 KB) but costs ~2.1 s cold; minified Brotli wins both baseline comparisons at **417.8 KB / 9 ms**, and is the speed-first policy. Legacy Photon still loses per-asset. |
| 2026-11-13 | UTF-8 BOM in transpose layout | DONE. The one-chunk filter trial declined line-transpose when a BOM made the first physical line longer than the rest, so the chunked path selected it while the default path did not. BOM is now head bytes: 28,244,466-byte line log 460,384 -> 11,041 B, 3 MB slice 84,844 -> 2,942 B, round-trip verified; T1 0 regressions. |
| 2026-10-30 | Word-token filter (#45) | DONE. Per-chunk trained dictionary, reversible 0x00 token stream, 1 MiB training/trial for speed. Full corpus **27,939,313 B (-53,098 / -0.190 %)**, enwik8 **-41,632 (-1.50 %)**, dictsrc -8,113, sourcetree -2,409, json -5,598; logs/CSV/exe unchanged. 211 lib + 30 integration green. |
| 2026-10-31 | Binary byte-plane mode | DONE. `-m byteplane` is a first-class Implode mode (tag 6, four chunk-table entries, `BYTE_PLANE4` TLV, decode interleaves). BMW M5 `.blend` (68,145,060 B): normal Neutron 21.07 MB, Brotli q8 10.55 MB, **byteplane 10.63 MB / 6.9 s encode / 0.7 s decode**; the 66 MB folder is **10.7 MB / 13.5 s**. Whole-file shuffle4 alone was 19.38 MB; independent plane chunks are the key. Remaining gap to Brotli q8 is **~0.8 %**. 212 lib + integration tests green. |
| 2026-10-29 | Adaptive-table FSE sizing | DONE (negative). Block-16 enwik8: 32K 2,527,109; 64K 2,499,326; 128K 2,483,143; 256K 2,474,212; 512K 2,469,029; 1M 2,467,036; 2M 2,464,930; static 2,464,913; mix3 2,378,318. Table overhead disappears as blocks grow, but the model gap remains; adaptive/delta tables cannot close ~3.6 %. Dead unless the context model changes. |
| 2026-10-29 | Chunked decode + cross-chunk history | PARKED (analysis). 8 chunks give apache 335 MB/s for +6.8 % (11.5 KB) and owid 111 MB/s for +2.9 %; android loses +53 %. A per-chunk 64 KiB history costs ~1-2 KB compressed ×8, which cannot recover 11.5 KB, and android needs far more. No format built; `--max-speed -jN` remains the opt-in. |
| 2026-10-01 | Idea 83 filtered estimate depth | DONE. Depth 2 when filtered. Neutron rep −38.5%, rest identical. 138+5 green. |
| 2026-10-01 | memcpy match expansion (C8) | DONE. Strided extend_from_within; +26% decode, identical bytes. C8 at 0.56x. |
| 2026-10-01 | Idea 60 extended rep slots (WONT measured) | Slots 1-3 nearly dead on greedy (154 hits); version cost unjustified. |



