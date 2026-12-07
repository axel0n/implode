# Design Decisions

Each decision records a one-line rationale. Detailed analysis lives in `BENCHMARKS.md`.

---

## Format & Container

| Decision | Rationale |
|----------|-----------|
| Magic `VDX1`, version u8 | Single-byte version is enough; no need for major/minor |
| Little-endian fixed header, big-endian TLV | Native loads for header; TLV matches rANS stream order (big-endian state) |
| xxHash64 for checksum | Fast, good avalanche, no crypto needed; CRC32 too weak, SHA-256 too slow |
| Independent chunks (not linked blocks) | Enables parallel decode; ~1.5% ratio cost on text is acceptable |
| Chunk table at fixed offset | Enables mmap/random access without scanning |
| 5 separate rANS streams | Per-symbol models beat interleaved single stream by ~3% on text |
| Stream order: Flag, Literal, Length, Offset, Offset-Low | Matches decoder's natural consumption order |
| rANS reversed encoding | Proven necessary for forward-only bitstream; `x = (x/f)*L + (x%f) + c` |
| `UNIFORM_PRIOR = 1` added to histogram | Two-pass encode is panic-free; wire format is exact without prior |
| `SCALE_BITS = 12`, `L = 4096` | Fits in u16; renorm at 2^23 fits in u32 without overflow |
| `STATE_LO = 1<<23`, `RENORM_SHIFT = 19` | `x_max(f) = f << 19`; `STATE_LO = L << (RENORM_SHIFT - 8)` holds |
| Payload = `[state_be][renorm_bytes_reverse]` | Decoder reads state from front, renorms from front |
| TLV lengths as u32 varint | Compact for small, handles large; varint = 1-5 bytes |
| Chunk entry = 16B (u64/u32/u32) | 64-bit offset for >4GB files; 32-bit sizes sufficient per chunk |
| `MAX_MATCH_LEN = 273` | Single token never exceeds; fits in 8-bit length code |
| `OFF_CTX = 6` (7 contexts) | Bit-length of offset; 7 rows × 224 alphabet = 1568 model entries |
| `OFF_ALPHABET = 224` | Covers high bits of offset with low 4 bits raw |
| Chunk v8 = per-context Huffman literals | Trial-encoded against rANS and kept only when smaller (stream+tables), so ratio can never regress; code lengths serialized as delta-symbol/byte pairs; v≤7 rANS path unchanged |

---

## Content Routing

| Decision | Rationale |
|----------|-----------|
| Magic > Extension | Bytes don't lie; catches misnamed files |
| `.bin` not a model extension | `.bin` = firmware/dump/db page; routing to "model" would be confidently wrong |
| `.gltf` = Text, `.glb` = Model | glTF is JSON; GLB is binary container |
| Passthrough = routing decision, not pipeline | User must know when we gave up; wrapped in container for consistency |
| Already-compressed check = magic + extension | GZIP magic is authoritative; extension catches `.tar.gz` as Archive |
| UTF-8 BOM is transpose head bytes | A BOM makes the first physical line longer than the rest. Treating it as head lets the line-transpose gate fire on real text files; 28.2 MB line log 460,384 -> 11,041 B, T1 0 regressions |

---

## LZ Matching

| Decision | Rationale |
|----------|-----------|
| Hash-chain matcher (not suffix array / binary tree) | O(1) insert, bounded memory, good enough for ≤8MB chunks |
| Fast = Greedy, Balanced = Lazy (1-ahead), Neutron = Optimal DP | Classic tradeoff: speed vs ratio; lazy wins ~2% over greedy |
| `lazy_ahead = 1` (2 at level≥6), `lazy_min_gain = 1` (2 at level≥3) | Standard zstd-style lazy; lookahead 1 catches most |
| Depth = 1+level (Fast), 8+3×level (Balanced), 32+12×level (Neutron) | Search budget scales with effort |
| Chain3 = on for Balanced≥3, Neutron always | 3-way chain walk catches 2nd/3rd best at 2× chain hops |
| Match window: 1MiB (Fast), 8MiB (Balanced), 64MiB (Neutron) | Larger window = better ratio, more memory; chunked anyway |
| Separate `chain_mask` from `hash_mask` | Chain period = window; hash period = bucket count; must differ |
| `MAX_CHAIN_ENTRIES = 1<<23` (8M) | Peak ~32MiB/worker regardless of chunk size |
| `DP_BLOCK = 1MiB` | Bounds DP arrays; rep state carries across blocks |
| `probe_lengths`: 3..8, max, max-1, powers of 2 | Full sweep is quadratic; these capture period & max |
| Length codes: 16 direct + 8 slot | Balances code space vs extra bits; tiles 3..273 exactly |
| Offset: 4 low bits raw + high bits slotted | Low bits most entropic; slotted high bits compressible |
| 4 repeat offsets + `REP0_SHORT` | Covers 95% of rep matches; 4 slots = optimal tradeoff |
| Multi-salt hash tables (`MultiHashMatchFinder`) | Decorrelates collision pile-ups; fixed budget split (`depth/ntables`), array salts (no alloc/byte); does NOT match differing bytes — offset-shifted keys are the follow-up |
| `BtMatchFinder` REMOVED (2026-09-28) | Degenerate BST by construction (increasing inserts ⇒ linked list) + unbounded DFS search = O(n²) on repetitive (2.8 MB: ~21 min, suite 49 s). Tree order was never used by search. Hash chain is strictly better; removal restores 69 ms / 2.3 s suite. Retracted the earlier "30% faster" claim (stale binary) |
| Balanced optimal DP gated at level ≥ 4 | Text +7.6% (beats Neutron-0); periodic −7.6% (DP rep approximation loses to lazy there); default level 0 unchanged and fast |
| Prime dictionary tables on encode | `prime_dictionary()` was never called → dicts were dead weight; decoder already supported dict matches. Enabling exposed: empty-stream decoder init + dict-floor bound (both fixed) |
| 32B compare stride (M6) | 4 ORed u64 loads per branch; exact via 8B fallthrough; ratio-neutral by construction |
| Nice-length chain exit, `best_match` path only (P8) | Cutoff invisible to optimal DP (which requests N>1 candidates); 32/64/128 by mode |
| IMPLODE_PROFILE env diagnostic | Per-chunk hist/parse/encode timing on stderr; zero overhead when unset |
| E1+E2 REVERTED (2026-09-28) | Lane-blob striping −10% decode A/B/A/B; flag-batch experiment ≈ 0. Estimator kept exact+serial (P8-cut/windowed estimates skewed models). Shared-stream interleave untried |
| S5 true PGO (2026-09-29) | RUSTFLAGS-only (no Cargo.toml change); +15–25% text, ratios identical; recipe in BENCHMARKS.md; needs llvm-tools component |
| M2 REVERTED (2026-09-29) | 4B head-only table: mechanism proven, end-to-end +16–149B (short takes lose vs literals). Lesson → idea 33 (price shorts vs literals in greedy choice) |
| Price short NEW matches vs literals (idea 33) | `SHORT_PRICE_LEN=8` gate with real tables + mirrored price state; rep/LDM/long bypass; estimate unpriced |
| E4 order-2 contexts: machinery kept, default reverted | Exact buf-derived b1/b2 everywhere (fixed clamp divergence, −690/−67/−416 B); 6-bit default lost to table cost (+5.6%); re-enable behind E10 |
| Split length model rep vs new (E8, chunk v2) | Two adaptive tables plus streams with per-kind DP pricers; v1 golden-anchored; static prior rejected (lengths bimodal) |
| Idea 8 REVERTED (2026-09-29) | v3 14-row offset split: all-worse (neutron rep +9.3%); 7 extra 224-symbol tables cost more than split saves |
| Idea 10 WONT (2026-09-29) | rANS precision is wire state (broke v1 golden); dual decoders not worth +0.5% |
| E5-lite backoff REVERTED (2026-09-29) | Global-prior blend: neutron rep +6.1% dilution beats text wins; net +3.5KB |
| 2-ahead lazy at level ≥ 3 (P7) | Stepped lookahead honoring lazy_ahead; level-0 byte-identical; L3 text −1.3% |
| Windowed parallel greedy (S1) | ≤8 windows ≥256 KiB for single-chunk inputs ≥512 KiB; 64 KiB history tail; LDM off in workers; rep reset (decoder-scoped); threads=0 now auto in planner; same threads → same bytes |
| M1 offset-shifted keys REVERTED (2026-09-28) | Bit-blind gain (byte cover vs bit cost) diverted cheap reps to far NEW matches; rep-feedback amplified noise ±2%. May return as DP edges (#23) with exact pricing |
| M1v2 greedy REVERTED (2026-09-30) | Bit-cost pricing done right, still 3.7x worse: compared shifted vs primary cost without matching coverage (fewer bytes can cost fewer bits). Greedy M1 closed for good; DP edges only |
| v4 offset delta coding REVERTED (2026-09-30) | 225th "same" symbol neutral end-to-end; DP never priced it; format bump unjustified. Chunk version stays 3 |
| v3 length ladder (idea 71) | 64 direct codes (3..66) + 7 slots; v1/v2 ladder frozen for decode; repetitive −25–36%, ≤2x criterion met |
| Stack-buffer candidates + 8B rep compare | A/B-verified +21% text balanced, byte-identical; M1v2 smuggle excised from the pick |
| Estimate stays exact+serial (reaffirmed 2026-09-30) | Even-sampling variant dropped uncommitted (wrong-token contexts, no win); homogeneity-gated depth still open as idea 75 |
| 1.5-pass greedy encode (idea 77) | Prefix-provisional prices (gate only) + single full parse with inline exact hist; DP keeps two-pass; ~1.8x + small ratio gains |
| Allocation-free best_match (idea 78) | Inline max replaces candidates+sort+Vec per position; equivalence-tested; walk −47%, identical bytes |
| Fast-mode package (idea 79) | Gate off + prefix skip + depth 2 + greedy push; fast text 1.93x median (criterion MET), rep 1.52x |
| Coverage-aware rep priority (idea 80) | Rep-vs-New flip gated on prices + len + match-density + bit-price; rep −13%, all else identical |
| Class literal contexts, chunk v4 (idea 81) | 8-class LUT replaces byte top bits, same tables; legacy frozen+golden-gated; net −2.6KB |
| v2/v3/v4 golden anchors (C1) | 32KB pinned fixture + worktree-built old encoders; ablation-era v4 rejected correctly, regenerated clean |
| Idea 23 WONT (2026-10-01) | dp_reps pollution real (proven by tripwires/traces) but decision-irrelevant (turbo refinements never fire); k-best would find the same optimum |
| Idea 24 WONT (2026-10-01) | Collapsed-vs-true offset price gap 0.03b/match (~500B ceiling); context carries no signal |
| C10 dict path GREEN (2026-10-01) | 128 KiB code dict (id 3) + trial auto-select; neutron text −3.40%, rep/incomp structurally unregressed |
| Numbers prefilter, chunk v5 (idea 82) | Marker+spaces pad, density gate, strict undo in decode; rep −28–52%, rest identical |
| Filtered estimate depth, neutron (idea 83) | Depth 2 (not 6) when filtered; neutron rep −38.5%, rest byte-identical by gate |
| memcpy match expansion (C8) | Strided extend_from_within; +26% decode, identical bytes; C8 at 0.56x |
| Idea 18 REVERTED (2026-09-30) | Rep-first exit: balanced rep −13% but fast +12%, neutron +42%; rep-priority chaos (M1 family); needs DP-edge pricing |
| Filter trials at trial level (2026-10-27) | `encode_chunk` ignored its level (used the pipeline's L4), so every Balanced-L4 filter trial was an optimal-DP encode. Explicit engine at L0 for L≥4: T1 gate 241.7 → 180.4 s, all 14 files byte-identical |
| Q2 gates Q3 (2026-10-27) | Balanced L4 re-encoded the DP's own sequences under self-built models (Q2) and only reparsed (Q3) when Q2 gained ≥0.04 %. Q2 predicts Q3's payoff ~25×; T1 180.4 → 130.3 s for +0.104 % bytes, Q3's linux/ghcn/apache sizes unchanged |
| Windowed parallel DP (2026-10-27) | `parse_optimal_range` per 64 KiB-aligned window, `repair_window_reps` stitching; serial path byte-identical. T1 L4 122.9 → 44.1 s for +278 B (+0.003 %), so the DP finally uses the workers the planner already had |
| One chunk up to 32 MiB (2026-10-27) | Windowed parsing makes one chunk strictly better than the 4-8 MiB chunk plan on both bytes and wall (8 MiB linux L4: −7.0 % / 2.2× vs two chunks). `ONE_CHUNK_MAX` cap bounds memory; `--max-speed` and floor 0 keep the old plan |
| Final encode kept `threads: 0` (2026-10-27 fix) | The filter-trial helper builds an explicit engine; commit `150ae29` used it for the final chunk encode too, silently serializing it. Trips pass 0, final passes the engine's worker count |
| Single-chunk decode uses the metadata pipe (2026-10-28) | One chunk was counted as "all CPUs" so `2*nthreads <= CPUs` failed, and the streaming decoder hardcoded `false`. One chunk = one worker + producer, ≥1 MiB: enwik8 0.243→0.151 s, owid 0.271→0.219 s, no wire/ratio change |
| Static literal coders not a decode fix (2026-10-28) | Forced Huffman/rANS on dense streams costs +2.7 % (CSV) to +10.7 % (text) bytes for 1.0-1.5× decode. No v18 on that premise; keep the adaptive model or change the decode structure. |
| Content-aware chunking for decode: opt-in only (2026-10-28) | 8 chunks give logs 335 MB/s decode (beats zstd 208) for +2.8 %, CSV 111 MB/s for +2.9 %. But `android.log` loses +53 % (long-range matches), failing the size gate, and +2.9 % violates C2's default budget. One chunk stays default; `--max-speed` is the opt-in. |
| Adaptive literal depth stays mix3 (2026-10-28) | class/mix cut model work but cost +3.0 %/+0.72 % on text for no decode, and +2.3 %/+0.88 % on CSV for 1.36×/1.20×, still 4-5× behind zstd. The per-bit range loop, not model count, is the cost. `IMPLODE_LIT_ADAPT` kept as a probe. |
| Balanced literal context 4 bits (2026-10-28) | 4 bits beats 3 on every T1 file: −25,151 B (−0.24 %) total, enwik8 −5,691 B, at +1-4 % encode and neutral decode. Field already rides per chunk, so no wire bump. |
| Tar-split filter reverted (2026-10-28) | Header/data split on `sourcetree.tar`: L0 trial 154,538 → 154,522 B (−16 B, 99.99 %). Headers already match at 512-byte stride and member data is contiguous; not worth tag 12/v18. The +5.5 % is the entropy coder. |
| Matched-rANS v18 rejected (2026-10-28) | 2*n_ctx static tables (class × matched) were +12-24 % on the literal stream and the forced path did not round-trip. mix3's gain is adaptive bit modelling, not the context split; reverted with the backend tag and v18. |
| v18 adaptive length/offset context (2026-10-28) | Length/offset already use the adaptive coder, so context rows are free: offset 14 rows (prev offset × current length ≥16), length 2 rows (prev length ≥16). Per-chunk flat-vs-context trial, v17/v18 recorded in the version byte. T1 −9,960 B, enwik8 unchanged; CSVs/logs gain. |
| v19 three-class context + combined trial (2026-10-28) | Versions 17/18/19 = flat/2-class/3-class. The trial compares the combined length+offset footprint (fixes iem +244), and 3-class (short <8, med 8-31, long ≥32) adds 1,411 B. Small chunks ≤512 KiB trial lit_ctx 4/6/8 and class/mix/mix3; notepad −2,114 B. T1 total 10,433,144 B, 228 tests green. |
| 12 parse windows (2026-10-28) | `PARALLEL_WINDOW_MAX` 8 → 12 on a 12-thread machine: T1 L4 10,433,144 → 10,432,767 B and 51.9 → 46.3 s. Each window still ≥256 KiB and history/rep repair unchanged. |
| FSE literal prototype (2026-10-29) | tANS/FSE backend tag 5, chunk v20, per-context rANS model tables, forced by `IMPLODE_LIT_FSE`. Decode 1.2-1.5× but bytes +2.3 % (CSV) to +13.5 % (small exe). Not default; needs richer contexts/table updates before it can compete with mix3. |
| FSE block adaptation/context/trial (2026-10-29) | v21 backend 6 adds per-block tables; 16 contexts is best but still +4.0 % enwik8 / +2.1 % owid vs static FSE and slower decode. `IMPLODE_LIT_FSE_TRIAL` never selects FSE. Logs +2.3-3.6 % for ≤1.1× decode, so no decode mode. FSE needs adaptive table updates, not partitioning. |
| Full SCORECARD re-baseline (2026-10-29, superseded) | 22 whole files at shipped `-j0` vs zstd `-T12`: 29,262,062 B / 149.4 s vs z19 31,184,456 / 167.3 s and z22 31,035,355 / 298.5 s. Superseded by the loss-fix pass: 28,806,542 B / 165.7 s, appliances now -23.8 % vs z22, hdfs +14.9 %. |

---

## LDM (Long Distance Matching)

| Decision | Rationale |
|----------|-----------|
| LDM = separate hash table, step grid, single-slot frontier | O(1) per step; finds matches > window at low cost |
| Enabled by default for Balanced/Neutron ≥ 8MiB | Build cost amortized; hurts small files |
| Step = 2 (Balanced), 1 (Neutron) | Tradeoff: denser table vs CPU |
| Key length = 8 (Balanced), 12 (Neutron) | Longer key = fewer false positives |
| Reuses normal length alphabet + order-1 offset stream | Only a distinct flag (`MATCH_LDM`) needed |
| `looks_promising()` heuristic | Avoids building table on random data |

---

## Entropy Coding (rANS)

| Decision | Rationale |
|----------|-----------|
| Table-based, branch-light hot loop | No `std::simd` on stable; isolated for later SIMD drop-in |
| Two-pass encode (estimate → build → encode) | Forward rANS impossible; backward needs models first |
| `estimate_hist` uses cheap parse (depth=2/6, no LDM) | Fast enough; histogram quality sufficient |
| 5 streams with independent models | Context separation > joint model; simpler decoder |
| Literal contexts: 1/3/4 bits (Fast/Balanced/Neutron) | `prev_byte >> (9-bits)` + `prev_was_lit` flag |
| Offset contexts: order-1 by `off_ctx(prev_off)` | Offset context matters; marginal prob used in DP pricing |
| `price_off_avg` = context-weighted mean | DP doesn't track prev_off; mean is least-wrong estimate |
| `Model::from_histogram` adds `UNIFORM_PRIOR` | Guarantees non-zero freq; wire round-trip is bit-exact |
| `RansEncoder::put_run` takes index, not model | Encoder has no public `new()`; seeded by `finish()` |

---

## Dictionaries

| Decision | Rationale |
|----------|-----------|
| 2 built-in: text (code), prose (docs) | Covers 90% of compressible workloads |
| Trainer = greedy frequent n-gram (not COVER) | Suffix array is vNext; this is 100-line drop-in |
| `df * (len - 2.5)` scoring | `df` alone = whitespace; `df*sqrt(len)` = bad head starves tail |
| `KEEP_PER_LEN = 32768` | Pool must exceed final selection to fill budget |
| 64 KiB target, min_docs=2, n-gram 4..48 | Fits L2; doc frequency = format-aware |
| Dictionary = prefix to match finder buffer | Offsets resolve identically encode/decode |
| `DICT_FINGERPRINT` TLV (8B) | Catches mismatched dict silently producing garbage |
| Dict-primed literal fallback (stride-sampled, ~4K counts) | Unseen contexts start from dict distribution, not uniform; encoder-only, zero wire risk |

---

## Parallelism

| Decision | Rationale |
|----------|-----------|
| `PARALLEL_THRESHOLD = 4MiB` | Below: single-threaded avoids rayon fork overhead |
| Chunk size: 2/4/8 MiB (Fast/Balanced/Neutron) | Neutron wants large chunks for LDM/DP; Fast wants small |
| Chunk count = max(ceil(total/target), threads) | Always enough chunks for workers |
| 64 KiB alignment | Helps hash chain alignment |
| Rayon pool = threads (clamped to chunks) | `threads=0` → auto; never more workers than chunks |
| Verify on by default | Round-trip correctness > performance; costs ~1 extra decode |

---

## CLI & UX

| Decision | Rationale |
|----------|-----------|
| `--mode fast/balanced/neutron` + `--level 0..9` | Mode = complete config; level = effort within mode |
| `implode dict-train` produces raw or VDXD | `--raw` for built-in; default VDXD for portability |
| `verify = true` by default | Silent corruption is worse than 2× CPU |
| Microsecond timing in bench | Sub-ms compress would show as 0ms |
| `--dict text|prose|path` | Built-ins by name; custom by file |

---

## Documentation & Reproducibility

| Decision | Rationale |
|----------|-----------|
| `prompt.md` is the single source of truth (mission, §0 handoff, §2 hard stop criteria, §9 commit/push discipline) | Enables resuming on any machine from git alone; stale `FORMAT.md`/`results.md`/`workflow.*`/`revolutionary_ideas.md` removed |
| Pinned benchmark blobs (`bench/corpus/*/all.bin`) are tracked; corpus source trees stay gitignored | A fresh clone must measure byte-identical inputs; third-party trees stay out of the repo. `.gitattributes` marks them binary |
| `lit_ctx` flag ablation REVERTED (2026-09-30) | The token-kind bit carries real signal — dropping it was worse on every compressible corpus (neutron repetitive +14%). Docs claimed the revert but the code had not been reverted; code is now the truth |
| Chunk v<5 with non-None filter tag is rejected (2026-10-04) | Filter header rides every chunk since v1 (None = 1 byte); Delta/Numbers tags are only valid at v5+. A corrupt v<5 tag previously decoded to residues; now a loud `CorruptStream`. Byte-identical on all goldens |
| C3 pathfinding audit (2026-10-04): neutron's text win is 80% literals | Neutron-vs-balanced stream split shows lit −13.7 KB of −17 KB total; levels buy only ~1 KB and balanced-L9 ≈ neutron-L0, so the 27 KB gap to zstd/19 is representation (lit 67.6K/bits 48.6K/off 34.8K), not parse effort. Next lever: #50 word-tokenize filter |
| Neutron over-matches periodic data (2026-10-04) | On repetitive, neutron takes +14K short reps vs balanced; diverse rep lengths explode the rep-length stream (9,577 B vs 1,119 B) and it loses by 2.5 KB. Same model-spread disease as idea 83. Rule: level ≤ 3 for periodic inputs |
| Token-substitution prefilters destroy what they reorganize (2026-10-04) | Words idea-50 probe: substituting content (vs Numbers' alignment padding) shrinks matches, fragments hash discovery, and a 44 KB table header sank text +8–13%. Gate arithmetic must be net-of-LZ, not gross token bytes. Stream-split variant untried |
| rANS prices are exact; no calibration lever exists (2026-10-04) | Idea-27 probe: predicted −log2 vs actual payload per stream all within +0.08% (total +0.01% ≈ 30 B). DP decisions already see true costs; residual is symmetric renorm noise. Same family as idea-32 WONT |
| Context coarsening flips sign by parser (2026-10-04) | Filtered-chunk lit-bits −1: balanced rep −203 B but neutron rep +1,746 B (+5.4%). Exact DP lives on fine contexts; greedy/lazy don't. Reverted, no mode carve-out for −200 B |
| Nice-length is per-mode-or-nothing (2026-10-04) | Idea-30 L0 tightening: balanced 64→48 pays (−6% time, +0.12% bytes) but fast 32→16 costs +0.62% text. Same knob, opposite signs — landed balanced-only, fast flat. Neutron's value is decorative (DP bypasses the exit) |
| The DP restart is lossless (2026-10-10) | Idea-26 probe: whole-chunk single-block DP moved rep +7 B / text −4 B (noise). dp_reps carries across 1 MB restarts and crossings are rare — no horizon to fix, bidir machinery would chase ±7 B |
| Parse+encode pipelining is architecturally blocked (2026-10-10) | Idea 63: `Models::build` consumes the FULL-sequence histogram after the complete parse (greedy 1.5-pass exactness depends on it), so no block can encode before the whole parse finishes. Pipelining needs per-block models = per-block tables on the wire — a format cost, not a threading task. Deprioritized behind #61 |
| Speed comes from coverage, not insert frugality (2026-10-10) | Skipping covered inserts (fast-only probe): +5% text, +2.2% rep, AND slower — sparser tables miss matches, literals advance 1 B while matches skip dozens. Inserts were never the bottleneck |
| Short-key rescue is a dead combination (2026-10-10) | Idea-14 rebuilt on idea-33 pricing: rep identical, text +317 B, speed ~2× worse. Profitable shorts among 8B-misses ≈ zero; per-insert hash cost dominates. For #61: sharding must cut per-insert work, not just parallelize it |
| Discovery is not the binding constraint (2026-10-10) | Idea-15 probe: exact-longest beats chains by 17–38% in match bytes, worth only hundreds of coded bytes (sublinear length coding + overlap). Gaps live in lit/bits/off coding, not discovery. Parse side is exact-enough (#23/#24/#26/#32 family) |
| Chain density is implicit search depth (2026-10-10) | Weak-hash probe: −2% text ratio at −20% speed — piled-up buckets widen depth-capped walks. Never tune hashes to bench numbers (collision luck); the honest knob is chain depth, parked until C6/C7 have slack |
| Windowed-rep repair (S1 correctness, 2026-10-11) | Transpose exposed silent windowed-only corruption ≥512 KB: local rep tokens valid only by slot-0-convergence luck. Repair rewrites global mismatches as explicit (always valid, deterministic, linear); byte-neutral on old corpora. Pinned by new replay test |
| Pad-then-transpose wins periodic data (2026-10-11) | v6 filter: numbers-pad equalizes lines, transpose concentrates columns (47/57 ≤2 distinct). Rep 29,859→10,146 (C4+C5-rep green). Transpose-first gate, numbers fallback; v6 golden anchored |
| Model concentrated extras, skip diffuse ones (2026-10-11) | #87: len-70 extras 50–99% below raw in 1–2 buckets → v7 direct ladder (no new streams/tables); off-slot extras diffuse across ~20 codes → stay raw. Prize-proportional scoping |
| Cache the gate's work, don't recompute it (2026-10-11) | Transpose padded twice (gate + apply, ~10 ms on rep). Variant now carries the padded buffer (Arc: moves stay pointer-sized, header unchanged, decoder rebuilds). −20–25% rep engine time, byte-identical by construction |
| Model C-rep70 extras, not off-slots (2026-10-11) | #87 probe: len code-70 extras 50–99% below raw (capped-273 pile-up), concentrated in 1–2 buckets; off-slot extras diffuse (top-8 = 31%). v7 = ladder extension (v3 precedent), not new streams; B stays raw |
| Verify binary freshness after restarts (2026-10-11) | Stale `target/` artifacts survived server restarts with coherent mtimes — benches ran an old binary showing §1-exact bytes. After any restart or suspiciously-unchanged numbers: `cargo clean`, rebuild, confirm timestamp + a behavior marker before trusting measurements |
| Invariant-blocked ideas close without builds (2026-10-11) | #2 SIMD (forbidden by §3.4), #16 BtFinder (forbidden by §3.5) → WONT citing the binding invariant, not measurements. #61 sharded-finder headline unshippable (determinism) with measured micro-deaths; C8 path documented as #86 Huffman-v7 |
| Default-auto stays opt-in (2026-10-11) | Trial costs ~1 ms (not the feared blocker), but the harness pins dict:none explicitly — a CLI-default flip moves no §2 number, and redefining "best" to include auto rows is harness creep vs no-dict zstd. Dicts live on the C10 track |
| PGO is a legitimate release process (2026-10-11) | Idea 65 shipped: script + committed profdata, `Cargo.toml` untouched. Criteria measured on the PGO binary are labeled as such; ratios byte-identical so C1/C2 can't be gamed by it — only timings move. C7 2.76→2.26 GREEN |
| Stream splits need selector bits or are contexts (2026-10-10) | Idea-50 as-written collapses: current-byte-class split unknowable pre-decode (~1 bit/lit kills it), prev-byte-class split = idea 81 shipped. Closed fully |
| Hybrids can't beat both parents (2026-10-10) | Idea-17 triage: lazy+DP hybrid sits between lazy and full-optimal (204,480, still red) on both axes — flips nothing, deepens C7. Byproduct: windowed-rep composition proven via slot-0 convergence + regression test |
| Optimal parsing is contraindicated on periodic data (2026-10-10) | Balanced rep L9 = 31,101 vs L0 = 29,859: exact DP over-takes short reps, rep table 8,249 B vs 1,119 B. Same spread disease as neutron-rep. C4's gap is models/pricing, never decisions |
| chain3-at-L0 is pure cost (2026-10-10) | Byte-identical rep+text, only slower. L3's rep win belongs to lazier lookahead (idea-29 gate stands). C4's remaining direction: digit-column transpose (high-order columns near-constant), i.e. a v6 filter |
| Dictionary content is the biggest remaining lever (2026-10-10) | Ceiling probe: perfect 128K/512K dicts save −30 KB/−63 KB on text (neutron+128K beats zstd/19, balanced+512K beats xz); current auto captures <20% of it. Gap is CONTENT (#39), not selection (#41 works). Default-auto is undecided (trial cost vs red C6/C7) |
| Document frequency generalizes, occurrences overfit (2026-10-10) | #39 tf-proxy reverted (+0.7%): bursty n-grams don't transfer to unseen text. Real COVER must discount bursts. Built-ins 1–3 are fingerprint-frozen — better dicts ship as NEW ids |
| Fresh-majority beats binary coverage (2026-10-10) | #39 sub-step KEPT: admit candidates with ≥50% fresh 8-grams instead of rejecting on any overlap — retrained 128K dict −2.5% (6,307 longer picks vs 13,472). CLI custom-id verify/decode is pre-existing broken (id-0 default, unknown ids unloadable); shipment needs new built-in ids |
| Dict ids are append-only (2026-10-10) | Shipped id 4 `rust` (128 KiB, fresh-gate trained on Rust sources): auto picks it on text (C10 → 4.9%), none on rep. Built-ins 1–3 bytes frozen; trainer nondeterminism (RandomState order) noted — shipped dicts are snapshots |
| Speed needs structure, not knobs (2026-10-10) | C6-text ✅ 1.93× but rep 2.64× / balanced-text 2.76×. Fast-rep profile shows no dominant phase (walk/consume/other spread, ~287 ns/iter). #28 probes miss L0 paths entirely. Ranked: #61 sharding, #63 pipelining, insert-skipping (risky vs C2) |
| Wire format has no standalone spec doc | `format.rs` (container v1) + `pipeline/generic.rs` (chunk v1–v6) are authoritative; `FORMAT.md` was materially stale and removed |

| Oracle headroom is too small for a selector (2026-10-29) | 22-file grid over default L4, auto dict, L6, L9, Max L2: size oracle -0.33 %, time-aware oracle -0.21 %. Best cells are slower levels, not complementary configs. No ML/portfolio model; fix concrete shape losses instead |
| Wide filters need target-level confirmation (2026-10-29) | hdfs PrefixTranspose width 48 won the L0/L3 sample and lost 20,117 B at L4. Only prefixes wider than 32 now confirm on 128 KiB at the target level; widths 16/24/32 are measured wins and skip it. hdfs -2.05 %, T1 byte-neutral |
| Simple quoted CSV is transpose-safe (2026-10-29) | Fully quoted fields with no embedded comma/escaped quote still split correctly on commas and are length-preserving to transpose. Mixed/embedded-comma rows stay rejected. Appliances 1,388,299 → 952,896 B (-31.4 %) |
| Data shape beats config choice (2026-10-29) | Oracle configs found <0.5 %; the quoted-CSV gate and wide-prefix confirmation found 31 % and 2 % on the two named losses. Next work is filter/parse shape coverage, not selector tuning |

| Filter trials can pick a bad wide prefix then give up (2026-10-29) | hdfs's wide PrefixTranspose loses at L4; after rejecting it, sweeping narrow widths at the target level finds PrefixSplit 17 and cuts 979,247 → 791,647 B. Keep the fallback scoped to failed wide prefixes so T1 stays byte-neutral |
| Fixed-record data wants a deeper chain, not a transpose (2026-10-29) | GHCN's transpose loses, but the record gate is a useful content detector: depth 44/nice 64 at L4 gives 494,039 B (beats zstd -22) at 3.2 s. Keep it L4-only |
| Adaptive updates at 1/16 are the new rate (2026-10-29) | `MOVE_BITS=4` beats 5 on every T1 file. v22/23/24 record the faster rate plus flat/2/3-class length context; v1-21 stay on 5. Rate 3 was smaller on exes but desynced MixedLitModel3, so it is rejected |
| ctx8 for adaptive literals only (2026-10-29) | 8 context bits cut 34,301 B on T1 at L4, but would add ~32 KiB of static literal tables at L0-3. Default 8 only at L4+; L0-3 stay 4, small chunks still trial 4/6/8 |
| Full-corpus 28.0 MB is the current baseline (2026-10-29) | 27,997,173 B / 172.4 s vs z19 31,184,456 / 180.3 and z22 31,035,355 / 353.0. Remaining losses: sourcetree +2.9 %, dictsrc +2.0 %, json +0.4 %. Next is a model/context improvement, not a selector |

| L4 depth 128 is the size/time point (2026-10-29) | Depth 96/128/192/256 swept with ctx8/rate4. 128 improved every T1 and full-corpus file; T1 10,239,238 B, full 27,997,173 B / 172.4 s (-10.22 % vs z19, -9.79 % vs z22). Higher levels keep the old ladder; >128 adds little for a large time cost |
| GHCN needs exact record detection (2026-10-29) | The broad record-transpose gate also fires on logs. Detect 270-byte records by newline phase instead and pin GHCN to depth 44/nice 64; default-128 files keep their depth |
| Last text losses are model-limited (2026-10-29) | After depth128 only sourcetree (+2.9 %), dictsrc (+2.0 %) and json (+0.4 %) lose. Rate3, depth>128 and opt_candidates>4 were measured dead ends; next is context mixing, not more search |

| Hadron is Neutron's DP with paid extra effort (2026-10-29) | The old MultiHash finder under an optimal DP lost to Neutron on every T1 file. Hadron uses the chain finder and Neutron's L4 search shape (depth128/hash20x2/4 cand/nice56/LDM64) plus ctx8, Q2 at all real levels, and Q3 gated by Q2 (always GHCN/width-17 prefix). Full 27,934,141 B / 259.7 s vs Neutron 27,992,411 / 176.8 |
| Never trial filters at Neutron's real level (2026-10-29) | Filter candidates at level 2 cost ~1.4 s per 512 KiB and were the main 648 s blowup. Trial at L0, then target-confirm wide prefixes and sweep narrow fallbacks. Neutron falls to 270 s |
| Hadron mode contract (2026-10-29) | Size point: <=2x Neutron wall and <= zstd -22 wall. Current: 58,270 B smaller than Neutron, 1.47x time, 259.7 s vs 353 s, -9.99% vs z22. Always-Q3 is only ~20 KB more for +64 s. Hadron target is 20% under z22; not met yet |

| Product modes are now Fast/Balanced/Neutron/Hadron/Photon (2026-10-29) | No real `.vdx` corpus, so mode names/tags can be product-facing. Old Balanced L4 became Neutron (default); old gated Neutron became Hadron; new Balanced sits between Fast and Neutron. Photon has stream (1 MiB) and browse (4 MiB seekable) profiles. `max` aliases Hadron |
| Hadron target is 20 % under z22 + xz -9e (2026-10-29) | Current Hadron is 27,934,141 B (9.99 % under z22). Target <=24,828,284 B with direct xz -9e comparison; time is unbounded. The remaining gap needs model/preprocessing work, not more Neutron-style Q3 |
| Photon is a separate benchmark axis (2026-10-29) | Do not compare Photon only to batch zstd. Compare against Brotli 11, streaming/seekable zstd, xz block mode, gzip -9 and LZ4 frame; metrics: ratio, startup, sequential decode, seek latency, memory |

| Fast is a speed tier, not a zstd -9 winner yet (2026-10-29) | Fast is greedy/depth11/2 MiB/no filters: 35,412,292 B / 11.2 s. It beats zstd -9 on size (35,704,991) but is 3.3x slower; zstd -12 (35,097,845 / 7.5 s) dominates it. More level tuning will not close this; the encoder speed is the blocker |
| Balanced beats zstd -15 at equal time (2026-10-29) | Balanced L2: 30,035,295 B / 26.3 s vs zstd -15 34,581,457 / 26.2 s, -13.1 % size. This is the tier's current win condition |
| Photon profiles are streaming/browsing, not batch tiers (2026-10-29) | photon-stream uses 1 MiB chunks for low startup; photon-browse uses 4 MiB chunks plus the container chunk table for seeking. Benchmark separately against Brotli 11, zstd streaming/seekable, xz block, gzip -9, LZ4 frame |
| Photon stream/browse modes retired (2026-12-05) | Not worth their encode time or code; `--offset/--length` range decode went with them. Mode tags 4/5 still decode (as Neutron). The photon-web CM site packs are a separate thing and stay |

| Photon reuses the container chunk table as its index (2026-10-30) | No new wire format. `PhotonFile` reads only the header, seeks to overlapping chunk payloads and decodes those; `range` is byte-exact. stream=3 MiB chunks/high model, browse=4 MiB chunks/high model. Full: stream 29,371,116/1.2 s decode/1.2 s range; browse 28,833,933/1.3 s/1.4 s |
| Photon-browse is the smallest full-corpus competitor (2026-10-30) | At 28,833,933 B it beats xz -9e 28,878,252, Brotli 11 29,558,676 and zstd -19 31,184,456. Parallel decode 1.3 s and range 1.4 s both beat xz full decode 1.6 s; Brotli/zstd full decode remains faster. Enwik8 range ~84 ms vs zstd -19 full ~112 ms |
| Photon metrics are separate from batch (2026-10-30) | Competitor suite: Brotli 11, streaming/seekable zstd, xz block, gzip -9, LZ4 frame. Measure ratio, full decode and 64 KiB range; harness `scripts/photon_bench.py`, probe `examples/photon_range.rs` |

---

## Non-Goals (Explicit)

| Decision | Rationale |
|----------|-----------|
| No real media pipelines | Stubs only; groundwork for vNext |
| No GUI / network / encryption | Compression only; UNIX philosophy |
| No SIMD on stable | Isolated hot loops; drop-in when stable |
| No `std::simd` / nightly features | Must compile on Rust 1.97.1 stable |
| No COVER trainer | Greedy n-gram is sufficient for v0.1 |
