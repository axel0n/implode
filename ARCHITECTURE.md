# Implode Architecture (code truth, HEAD `b54839f`)

## 1. Pipeline per mode (`implode-core/src/pipeline/generic.rs`)

Per-chunk flow in `compress_chunk_with`: prefilter → `parse_params` → parse →
`Models::build` → `encode` (per-stream coder trials, smallest wins) → `assemble` →
raw-store fallback (payload ≥ input ⇒ stored verbatim, +2 B). Decode mirrors it.

- **Fast**: one greedy parse, no price models (provisional prefix skipped, idea-33 gate
  off). Levels pick chain depth 3/4/6/8/11/16/24/32/48/64 (L0 default = 3; L4 = the
  pre-0.4.10 fixed depth 11), window 2 MiB.
- **Balanced**: lazy greedy (2-ahead lookahead at L≥3) at L0–3 with provisional models
  from a 64 KiB prefix estimate; optimal DP at L≥4. 3 context bits. Two-pass.
- **Neutron**: full estimate models + optimal DP always. 4 context bits, min_match 3.
  Levels scale depth 32→140, DP candidates 8→26.

## 2. Match finder (`lz/matcher.rs`, `lz/ldm.rs`)

Hash-chain finder over dict-prefix + input. 8-byte key, splitmix64 finalizer into a
`2^hash_bits` u32 head table; position-keyed chain table sized to the window.

| | Fast | Balanced | Neutron |
|---|---|---|---|
| tables × bits | 1 × 16 | 2 × 20 | 2 × 20 |
| chain depth | ladder 3…64 (L0 = 3) | 8+3L | 128 (L0: 8) |
| min_match | 4 | 4 | 4 |
| window | 2 MiB | 8 MiB | 64 MiB |
| nice-len exit | 32 (L≥5: 64) | 48+2L | 56 |

Multi-salt tables decorrelate collision pile-ups. 4 LZMA-style repeat slots. LDM is a
separate grid table (min_match 64 / 32+8L / 48+16L, window 64M/64M/256M, step 8/2/1),
enabled in Balanced/Neutron on files ≥ ~8 MiB. Only `unsafe` in the crate lives here
(`read_unaligned` 8-byte compares) and in match-copy, each with a `SAFETY:` comment.

## 3. Parser

Greedy (Fast), lazy with 2-ahead (Balanced L0–3), optimal DP over 1 MiB blocks with rep
state carried across restarts (Neutron, Balanced L≥4). Prices are exact `-log2` from the
estimate tables; greedy uses provisional 64 KiB-prefix models (Fast: none). Short-match
vs literal gate (idea 33), rep-priority/coverage gates, provisional prefix 64 KiB.

## 4. Entropy coding

Six length-prefixed streams: `flag lit len rep off bits`. Wire order flag, lit, len,
off, rep, bits. `bits` is always raw (4-bit offset lows + length/offset extra bits).

| stream | coders trialed (smallest wins) |
|---|---|
| flag | rANS order-0 (1 model) vs order-1 (8, prev-flag ctx) → v9 |
| lit | rANS per-ctx vs Huffman per-ctx tables (v8) vs adaptive range `LitModel` (class / exact-512 / 2-mix / 3-mix, matched-literal nodes) → v8/v10/v11/v13/v14/v15 |
| len, rep | rANS single models vs adaptive `BitTreeModel(1,7)` each → v12 |
| off | rANS 7-row (ctx = clamped bit-length of prev offset) vs adaptive `BitTreeModel(7,8)` → v12 |

rANS: 12-bit precision (L=4096), `STATE_LO=2^23`, uniform prior 1, wire `[u32 BE
state][renorm bytes reversed]`; tables as sparse pair lists. Range coder: LZMA
constants (11-bit probs, move-bits 5, top 2^24), `u16` probs init 1024; mixers blend by
integer average (`/2`, `/3`) — no floats. **No SIMD**: stable Rust only; `std::simd`
appears solely in comments. Current chunk version 15, min decode 1.

## 5. Content routing and transforms

`routing.rs`: 16-byte magic probe against a signature table → content class +
passthrough flag; else extension table; else Generic. Precompressed classes
(images, audio/video containers, archives) are wrapped, not recompressed. Pipelines:
`generic` is the real LZ path; image/video/model are identity stubs, audio is delta.
Pre-LZ filters, chosen per chunk by gates and undone post-decode: `None`, `Delta(d)`,
`Numbers(w)` (0xFF space-pad of digit runs), `Transpose(w,s,h)` (padded line-matrix
transpose). Parameters ride the chunk filter header.

## 6. Threading

Rayon `par_iter` over chunks in both directions (`parallel.rs:393,:746`); chunks are
independent (own tables, own history window) which is what makes this valid. Chunk
targets 2/4/8 MiB (Fast/Balanced/Neutron); inputs ≤4 MiB stay single-chunk; boundaries
64 KiB-aligned; explicit `-j` pins chunk count. Single-chunk inputs parallelize the
greedy parse instead (windowed spans with 64 KiB history tails + rep-state repair).
`verify` (default on) fully decompresses and compares. Same config + same threads ⇒
byte-identical output.

## 7. Stage split, ~10 MB text (measured, not estimated)

File: `all.bin` ×6 = 10.8 MB in TEMP (periodic at 1.8 MB, so ratio 0.0558 flatters vs
0.1112 fresh; 3 chunks ≈3.6 MB, Balanced, `--dict none`, 12 threads). 532,402 seqs
(370,118 lit / 162,284 matches, mean 64.3 B); 2,497 LDM matches. Wall 190 ms
(54 MB/s), verify 31 ms. Per-chunk engine times (`IMPLODE_PROFILE`):
**hist ~14 ms, parse ~175 ms, encode ~38 ms**. Parse phases (`IMPLODE_PARSE_PROFILE`,
largest span): walk ~35–45, consume ~27–36, other (uninstrumented) ~56–58, lazy ~14–15,
rep ~10–12, advance ~9, choice ~8 ms. **Decode 33.1 ms total (311 MB/s)**; the tree has
no decode timers — structurally it is pass 1 (flag decode + counts) then pass 2
(expand loop: literals, lengths, offsets, match copies) per chunk, chunks in parallel.

## 8. Wire format (`format.rs`, chunk payload in `pipeline/generic.rs`)

Container `VDX1`, `FORMAT_VERSION = 2` (u16, readers reject greater). 56-byte
little-endian fixed header: magic 0–4, version 4–6, content_type 6, mode 7, flags 8,
lossy_quality 9, header_len 10–12, dict_id 12–16, original_size 16–24,
compressed_size 24–32, xxh64 checksum 32–40, chunk_count 40–44, tlv_len 44–48. TLV
region (`PIPELINE`, `DICT_FINGERPRINT`, …; unknown tags skipped), then the chunk table:
16-byte entries (`u64` original offset, `u32` original size, `u32` compressed size)
exactly tiling the body. Format 2 adds the compact `vx` container for tiny
single-chunk files (original ≤ 1 MiB, no dict, no lossy): `vx` | flags | content∪mode
| varint orig | varint body | varint dict_id(0) | u64 checksum | body — ~15 B
overhead, no chunk table, informational TLVs dropped (decode never reads them).
`dict_id`: 0 none, 1 text (64 KiB), 2 prose (64 KiB), 3 code
(128 KiB), 4 rust (128 KiB); the fingerprint TLV must match the resolved dictionary or
decode errors; unknown ids error. Chunk payload: backend byte (0 store / 1 rANS /
2 arith-reserved / 3 Huffman), version byte, modes byte if ≥9, varints (orig_len,
ldm_on, min_match|repcount, lit_ctx_bits, n_seq, dict_len), filter header, tables (or
just `n_ctx` for adaptive streams), framed streams. Golden pairs v1–v10, v12–v15 pin
backward decoding.
