# The `.vdx` format

Normative description of the Implode Engine container ("generation 1", magic `VDX1`) and the
chunk payloads inside it. Written so that the format can be **frozen**: a reader that
implements this document and nothing else decodes every file this encoder has ever produced,
and the rules for changing the format are at the end.

Two independent version numbers, and they move separately:

| version | where | current | rules |
| --- | --- | --- | --- |
| container format | header bytes 4..6 | `2` | a new value means the *header* layout changed; readers reject versions they do not know |
| chunk payload | payload byte 1 | `24` | a new value means the *payload* layout changed; readers accept `1..=current` (see the version gates below) |

The byte order is little-endian everywhere **except** TLV record headers, which are
big-endian (they are diagnostic and were written that way from the start).

Source of truth: `implode-core/src/format.rs` (container), `implode-core/src/pipeline/generic.rs`
(chunk), `implode-core/src/filters.rs` (filters), `implode-core/src/entropy/` (coders).

---

## 1. Container

A `.vdx` file is `header | body`. The header ends after the chunk table; the body is the
chunk payloads concatenated **in chunk-table order**.

### 1.1 Full header (`VDX1`)

Exactly one of two header shapes. The full header is used for everything except tiny files
(§1.4). All fields little-endian.

| offset | size | field | notes |
| --- | --- | --- | --- |
| 0 | 4 | magic | ASCII `VDX1` |
| 4 | 2 | format version | `1` or `2`; `> 2` is rejected |
| 6 | 1 | content type | `0` generic, `1` text, `2` image, `3` audio, `4` video, `5` model, `6` archive; anything else is an error |
| 7 | 1 | mode | `0` fast, `1` balanced, `2` neutron, `3` hadron, `6` byteplane; `4`/`5` (retired photon-stream/photon-browse) decode as ordinary chunks; anything else is an error |
| 8 | 1 | flags | see §1.5 |
| 9 | 1 | lossy quality | redundant copy of the `LOSSY_PARAMS` TLV's quality; `0` when lossless |
| 10 | 2 | header length | **must** equal `56 + tlv_len + 16 * chunk_count`, and must fit a `u16` |
| 12 | 4 | dictionary id | `0` = none |
| 16 | 8 | original size | bytes of the input the file was made from |
| 24 | 8 | compressed size | bytes of the body (sum of chunk payloads) |
| 32 | 8 | checksum | xxHash64 of the original input |
| 40 | 4 | chunk count | **≥ 1**; `0` is an error (an empty file still has one chunk, of size 0) |
| 44 | 4 | TLV length | bytes of the TLV region, `0` if absent |
| 48 | 8 | reserved | must be written as zero, ignored on read |

Then, immediately: the TLV region (§1.2), then the chunk table (§1.3). The body starts at
`header_len`.

### 1.2 TLV region

A sequence of records, each `u16 tag` (big-endian), `u16 length` (big-endian), then `length`
bytes of value. Readers **must skip** records with unknown tags: that is what lets the
format add fields without breaking old readers, and it is why the region exists at all.

| tag | name | value |
| --- | --- | --- |
| `0x0001` | `LOSSY_PARAMS` | lossy parameters, present iff the `LOSSY` flag is set |
| `0x0002` | `PIPELINE` | UTF-8 name of the pipeline that produced the body, e.g. `generic` |
| `0x0003` | `SOURCE_FORMAT` | UTF-8 sniffed source format, e.g. `png`; informational |
| `0x0004` | `ENCODER` | UTF-8 encoder build string, e.g. `implode-core/0.3.0` |
| `0x0005` | `DICT_FINGERPRINT` | xxHash64 of the dictionary body, 8 bytes |
| `0x0006` | `BYTE_PLANE4` | four-plane stride-4 layout descriptor |
| `0x0007` | `SOURCE_MTIME` | original modification time, little-endian Unix seconds (`i64`) |
| `0x0008` | `SOURCE_MODE` | original permission bits (`u32`) |
| `0x0009` | `SOURCE_NAME` | original filename (UTF-8), used to restore `.tar.gz`-style names |
| `0x000A` | `DICT_PAYLOAD` | raw custom dictionary payload, so the archive is self-contained |

`LOSSY_PARAMS` is emitted first and its value is 10 bytes: quality, and the transform's
parameters. A container with the `LOSSY` flag set does **not** decode bit-exactly; a reader
that cannot honour the recorded transform must return an error rather than silently produce
lossless-looking output.

### 1.3 Chunk table and body

`chunk_count` entries of 16 bytes each:

| offset in entry | size | field |
| --- | --- | --- |
| 0 | 8 | `original_offset` — this chunk's offset in the *original* input |
| 8 | 4 | `original_size` — this chunk's length in the original input |
| 12 | 4 | `compressed_size` — this chunk's length in the body |

Chunks are independent: each carries its own entropy tables, so chunk *i* needs nothing from
chunk *i−1* and any subset can be decoded in any order, in parallel, with no shared state.
The price is ratio (no cross-chunk matches): a deliberate trade recorded in `DECISIONS.md`.

A decoder must check, before decoding anything:

1. `header_len` agrees with `tlv_len` and `chunk_count`, and the file holds that many bytes.
2. The chunk table's `compressed_size` values **tile the body exactly** in table order: the
   body must be `sum(compressed_size)` bytes, no more and no less.
3. `original_offset`s are consistent with the `original_size`s (they form the input layout).
4. Each decoded chunk is exactly `original_size` bytes, and the decoded total is exactly
   `original_size` (§5, "declared sizes are claims").

### 1.4 Compact header (`vx`)

Files with a single chunk that is the whole input, at most **1,048,576** bytes, no dictionary,
no lossy transform, and no `LOSSY_PARAMS`, `DICT_FINGERPRINT`, `DICT_PAYLOAD`,
`SOURCE_MTIME`, `SOURCE_MODE`, or `SOURCE_NAME` record, use a two-byte-magic form:

| offset | size | field |
| --- | --- | --- |
| 0 | 2 | magic `vx` |
| 2 | 1 | flags |
| 3 | 1 | `content_type | (mode << 3)` (mode 0..=6) |
| 4 | varint | original size |
| .. | varint | compressed size |
| .. | varint | dictionary id |
| .. | 8 | checksum, little-endian |
| .. | — | body: one chunk payload, to the end of the file |

The compact form is exactly equivalent to a full header whose single chunk has
`original_offset == 0`, `original_size` equal to the header's `original_size` and
`compressed_size` equal to the header's `compressed_size`. Readers dispatch on the magic:
four-byte `VDX1` first, then `vx`. An unrecognised magic is `BadMagic`, never a guess.

### 1.5 Header flags

| bit | name | meaning |
| --- | --- | --- |
| 0 | `LOSSY` | a lossy transform was applied; decoding is not bit-exact |
| 1 | `RAW_STORE` | the body is the input verbatim (nothing compressed it) |
| 2 | `FILTER_DELTA` | a delta/predictive filter shaped the chunk data |
| 3 | `FILTER_DELTA_N` | that delta is distance-N rather than distance-1 |
| 4 | `LDM_USED` | long-distance matching contributed at least one sequence |
| 5 | `OPTIMAL_PARSE` | the optimal parser picked the sequences |
| 6 | `PASSTHROUGH` | the encoder deliberately did not try to compress (already-compressed input) |
| 7 | `FILTER_NUMBERS` | the fixed-width-numbers filter was applied |

Bits 0..6 are the format-1 set. **Unknown bits must be ignored**: they are what future
versions use to say "there is more to know", and a reader that errors on them cannot read a
forward-compatible file.

---

## 2. Chunk payload

A chunk payload is `prefix | tables | streams`. Every field below is present in every version
unless a version gate says otherwise; the gates exist because the format grew in place, and
the decoder must keep reading the old shapes forever.

### 2.1 Prefix

| field | encoding | present |
| --- | --- | --- |
| backend | `u8`: `0` store, `1` rANS, `2` kzx context mixing (Hadron; §2.6), `3` Huffman literals, `4` fast-decode (§2.7), `5` tANS/FSE literals (v20), `6` block-adaptive tANS/FSE (v21) | always |
| chunk version | `u8`, `1..=24` | always |
| modes | `u8`, §2.2 | version ≥ 9 |
| original length | varint | always |
| LDM used | varint (`0`/`1`) | always |
| `min_match | (rep_count << 8)` | varint; `min_match` is 3..=8, `rep_count` is the number of repeat offsets (4 today) | always |
| literal context bits | varint, `≤ 8` | always |
| sequence count | varint, `≤ original_length + 1` | always |
| dictionary length | varint; **must equal** the dictionary the decoder was given | always |
| filter header | §2.4 | always |

`backend == 0` (store) short-circuits: the payload is the raw chunk bytes and nothing after
the two header bytes is parsed. Backends `2` and `4` have their own layouts (§2.6, §2.7). Otherwise the prefix is followed by the tables and streams
below. The varint is LEB128: seven bits per byte, low group first, high bit set = "another
byte follows", at most 10 bytes, and a varint that would overflow 64 bits is an error.

### 2.6 Backend 2: context mixing

After the two prefix bytes the payload is a kzx 0.1.1 stream (`Profile::Generic`, memory
log2 22) over the raw chunk; no filter, no dictionary. Decoders cap its output at the chunk
limit and its model memory at what that profile needs. Written only by Hadron.

### 2.7 Backend 4: fast-decode

Written by `--fast-decode`. Prefix bytes, then `varint(original length)`
`varint(dictionary length)` `filter header` and the body (`pipeline/generic/fastlz.rs`):

```text
body      = varint(n_blocks) block*
block     = varint(n_lits) varint(n_seq) literals [sequences if n_seq > 0]
literals  = 0 raw bytes | 2 rle byte
          | 1 k:u8 [map: 256 nibbles if k > 1] table*k varint(len0..len3) s0 s1 s2 s3
sequences = table(ll) table(ml) table(of) varint(len) bits
table     = last_symbol:u8, then 4-bit code lengths (≤ 11) for 0..=last, low nibble first
```

Codes are canonical, LSB-first. Literals split into four streams of `ceil(n/4)` symbols
(the last shorter); each literal uses table `map[previous literal of its stream]`, with 0
before a stream's first literal. A sequence is three codes (literal run, match length − 1,
offset value) followed by their extra bits in the same order. Values below 16 are their own
code; above that, code `16 + 2(n − 4) + b` covers `[(2 | b) << (n − 1), +2^(n−1))` with
`n − 1` extra bits. Offset values 0–3 reuse repeat distance k (moved to the front; start
`[1, 4, 8, 16]`, carried across blocks); otherwise the distance is `value − 3` and is pushed
to the front. Distances may reach into the dictionary prefix.

### 2.2 Modes byte (version ≥ 9)

| bit | name | meaning |
| --- | --- | --- |
| 0 | `LIT_HUFF` | literals are Huffman-coded; the literal section holds code tables |
| 1 | `FLAG_ORDER1` | flags are coded under an order-1 (previous-flag) context |
| 2 | `LIT_ADAPT` | literals are coded with the adaptive binary range coder; **no** literal tables are transmitted |
| 3 | `LEN_ADAPT` | length streams are range-coded; no length tables |
| 4 | `OFF_ADAPT` | the offset stream is range-coded; no offset tables |
| 5 | `LIT_ACTX` | adaptive literals use the exact-previous-byte context (version ≥ 13) |
| 6 | `LIT_MIX` | adaptive literals use the mixed model (version ≥ 14) |
| 7 | `LIT_MIX3` | adaptive literals use the three-model mix (version ≥ 15) |

An encoder is expected to try the candidates and keep the smallest; the decoder only has to
obey the bits. A bit whose version gate is not met (e.g. `LIT_MIX3` in a v13 payload) is
corrupt input, not "ignore it".

### 2.3 Tables

The tables are exactly the models the streams were coded with, in stream order, so a reader
can rebuild state without lookahead. For version ≥ 9:

1. `varint` literal context count `n_ctx`, which **must** equal `1 << literal_context_bits`.
2. Literal section, by mode: nothing when `LIT_ADAPT`; the Huffman code tables when
   `LIT_HUFF`; otherwise `n_ctx` rANS frequency models (one per literal context).
3. Flag section: the order-1 context tables when `FLAG_ORDER1`, otherwise one flag model.
4. Length section: the new-match and repeat-length models, unless `LEN_ADAPT`.
5. Offset section: one rANS model per offset context, unless `OFF_ADAPT`.

Versions 8 (`LIT_HUFF` without a modes byte) and 1..7 (rANS literals) have their own, older
`write`/`write_tail` shapes; those payloads are frozen and the gates in `decode_chunk` are the
reference.

An rANS frequency model is serialised as: `u16` alphabet size (little-endian), `varint` number
of used symbols, then per used symbol a `varint` delta from the previous symbol index (minus
one, so the first delta is the index itself) and a `varint` raw count. Only non-zero entries
appear; vocabulary is from `entropy/rans.rs`. Probabilities are normalised to a 12-bit total
(`SCALE_BITS = 12`, `L = 4096`), and the normalisation is recomputed identically on both
sides, so it is not on the wire. The adaptive binary range coder (`entropy/rc.rs`) has an
11-bit probability total (`PROB_TOTAL = 2048`) and an adaptation shift of 5 on v1-21
(4 on v22+); its models are rebuilt from scratch by the decoder, which is why
`LIT_ADAPT`/`LEN_ADAPT`/`OFF_ADAPT` carry no tables.

### 2.4 Filter header

One tag byte, then the filter's parameters as varints:

| tag | filter | parameters |
| --- | --- | --- |
| 0 | none | — |
| 1 | delta | distance, `≥ 1` |
| 2 | fixed-width numbers | width, `1..=255` |
| 3 | numbers + transpose | width `1..=255`, stride `≥ 2`, head length |
| 4 | even/odd byte planes | — |
| 5 | CSV columnar | head length, complete rows, complete columns, tail length |
| 6 | x86 branch conversion (E8/E9) | — |
| 7 | line-prefix transpose | width, complete rows, head length, tail length, mask length, mask bytes |

The tag byte was written even by version-1 payloads, but versions < 5 only accept tag 0, and
the transpose filter requires version ≥ 6 (its table layout did not exist before). Tag 4 is
the reversible `out = data[0::2] ++ data[1::2]` split used for UTF-16 text: it separates the
zero high-byte plane from the character plane, carries no parameters, and is
length-preserving. Old readers reject it as an unknown tag rather than misreading the payload.

**Tag 5 (CSV columnar)**: every complete row is split on `,` and the fields are emitted column by
column (fields inside a column separated by `,`, columns separated by `0x00`). Commas and row
newlines are replaced exactly, so the transform is length-preserving. The leading partial row
(`head`) and trailing partial row (`tail`) are copied verbatim: chunk boundaries are not row
boundaries. Quoted fields and NUL bytes are rejected by the gate.

**Tag 6 (x86 BCJ)**: the 32-bit relative operand of every `E8`/`E9` (call/jmp) is rewritten as an
offset from the start of this chunk by adding the instruction position. Decoding subtracts the
same position. Only the four operand bytes change and the scanner skips them, so encode and
decode visit identical positions. No parameters: the chunk start is the origin.

**Tag 7 (line-prefix transpose)**: the first `width` bytes of every complete line are taken
column-major; the message remainders stay line-major. Lines shorter than `width` are marked in a
bit mask (`mask_len = ceil(rows/8)`, empty when every line is long enough) and copied whole into
the message section. The leading partial line (`head`) and trailing partial line (`tail`) are
copied verbatim: chunk boundaries are not line boundaries. Output is the input plus the mask
bytes, so it never shrinks by construction; the win comes from what the LZ stage does with the
columns. Old readers reject it as an unknown tag.

### 2.5 Streams

Six streams, in this fixed order, each transmitted as `varint length` + that many bytes:

| order | stream | contents |
| --- | --- | --- |
| 1 | flags | one symbol per sequence: literal, match, LDM match, or one of the repeat kinds |
| 2 | literals | the literal bytes, under the chosen literal coder |
| 3 | lengths | match and repeat lengths |
| 4 | offsets | offset codes |
| 5 | repeat lengths | lengths for the repeat arms (version ≥ 2) |
| 6 | extra bits | raw LSB-first bits: offset low bits and offset high bits |

An empty stream is written as length 0, never omitted. The last stream is a raw bit stream:
LSB-first within each byte, no per-symbol framing, exactly as many bits as the code paths
consume (`BitWriter` in `entropy/rans.rs`). Reading it is what lets the decoder tell a
truncated payload from an exhausted one.

The `bits` stream is the one place the decoder reads *out of band* information in bulk (offset
extras), and it is also the only stream whose length does not follow from the sequence count,
so a reader must verify that every stream is fully consumed and none is over-consumed: a
leftover byte or a read past the end is corrupt input.

### 2.6 Sequence semantics

A sequence is a literal byte or a match copy, in flag order, and the two halves have an
important independence property: **flags, lengths and offsets never read the output**; only
literals do (their context bytes, and the matched-literal byte). The expand loop is
implemented as two halves because of this (`MetaState` = metadata, `Consumer` = literals and
copies, see BENCHMARKS.md 2026-10-18 (2)), and any reimplementation may decode them in either
order or in parallel, as long as the emitted byte sequence is the same.

Match semantics:

* `off` is a distance back into the already-produced output, `off ≥ 1`.
* `off > output.len()` is corrupt input; check it **before** any state change, so a rejected
  sequence cannot leave the repeat cache inconsistent.
* Matches may overlap their own output (run-length style); copy byte by byte in that case.
* A new match updates the repeat cache; an LDM match does not. A repeat flag selects one of
  the four repeat offsets and moves it to the front.
* `min_match` from the prefix bounds the shortest match the encoder may emit; the decoder does
  not need it except as a validity check.

---

## 3. Version history

| chunk version | what it added |
| --- | --- |
| 1 | first frozen shape: rANS literals; repeat lengths ride the length stream and the repeat-length stream is empty |
| 2 | the repeat-length stream |
| 5 | the filter header (only `none` accepted below this) |
| 6 | the transpose filter |
| 7 | separate literal/offset coding shape (`CHUNK_VERSION_RANS_LIT`) |
| 8 | Huffman literals, code tables instead of literal models |
| 9 | the modes byte, order-1 flag contexts |
| 10 | adaptive (range-coded) literals |
| 11 | the matched-literal context for adaptive literals |
| 12 | adaptive length/offset streams (`CHUNK_VERSION_ADAPT2`) |
| 13 | the exact-previous-byte literal context (`LIT_ACTX`) |
| 14 | the mixed literal model (`LIT_MIX`) |
| 15 | the three-model literal mix (`LIT_MIX3`) |
| 16 | the adaptive offset low-nibble stream |
| 17 | the `Deint` (UTF-16 plane split) wrapper and plain prefix-split filter |
| 18 | adaptive length/offset models with a two-class match-length context (offset 14 rows, length 2 rows) |
| 19 | three-class match-length context (short/medium/long; offset 21 rows, length 3 rows). The encoder trials flat/2-class/3-class per chunk and writes 17/18/19 accordingly |
| 20 | tANS/FSE literals with the rANS model tables (backend 5; experimental, forced by `IMPLODE_LIT_FSE`, flat length/offset only) |
| 21 | block-adaptive tANS/FSE literals, per-block 1/4/16 context tables (backend 6; experimental, forced by `IMPLODE_LIT_FSE=blocks`) |
| 22 | faster adaptive probability updates (`move_bits=4` instead of 5), flat match-length context |
| 23 | same faster updates, two-class match-length context |
| 24 | same faster updates, three-class match-length context. Non-FSE chunks write 22/23/24; the pinned v20/v21 FSE chunks keep the legacy rate |

Container format `1` is the original header; format `2` adds the compact `vx` header shape
(§1.4). Nothing else changed between them, which is why one parser reads both.

Frozen anchors: `implode-core/tests/data/container_v1_full.vdx` (a real format-1 file) and
`v1balanced.vdx` … `v15balanced_text512k.vdx`, plus
`v18balanced_owid1m.vdx` (two-class), `v19balanced_github.vdx` (three-class),
`v20fse_text256k.vdx` (FSE literals) and `v21fseblocks_text256k.vdx` (block FSE).
`golden.rs` decodes every one of them and compares
against the recorded payload, so any change to the decoder that breaks a historical file
fails the test suite.

---

## 4. Decoder obligations

These are requirements, not suggestions; each one is enforced today and each is worth an
explicit error message rather than a default.

1. **No allocation from a declared size.** `original_size` in the header, a chunk entry's
   `original_size`, and every length field in a payload prefix are attacker-controlled. A
   few hundred bytes can honestly claim 87 TB. Allocate from bytes actually held; size the
   output from what decoded, then compare with the claim.
2. **Length checks before reads**, everywhere: file ≥ 56 bytes, header present, chunk table
   present, each payload ≥ 2 bytes, each stream length within its payload, each varint within
   its stream.
3. **Structural consistency**: `header_len` matches, the chunk table tiles the body, the
   decoded lengths match the table, `n_ctx == 1 << bits`, `min_match ∈ 3..=8`, `bits ≤ 8`,
   `n_seq ≤ original_length + 1`, `dict_len` equals the dictionary in hand.
4. **Unknown TLV tags are skipped; unknown flag bits are ignored.** Unknown *version
   numbers* and unknown *backend/enum values* are errors.
5. **A corrupt input returns an error.** It must never panic, never hang, and never allocate
   unboundedly. `fuzz/` and `implode-core/examples/fuzz_decode.rs` are the standing check for
   this, and `tests/security.rs` asserts it for declared-size bombs and truncated containers.
6. **Lossless is bit-exact.** The only containers allowed to decode differently are those
   with the `LOSSY` flag; for those, the parameters are on the wire and the transform must be
   applied as recorded.

---

## 5. Changing the format

1. **Any wire change bumps the chunk version** for a payload change, or `FORMAT_VERSION` for a
   header change. Never reuse a version number.
2. **Add a golden file** produced by the old encoder for the new shape and keep decoding the
   old ones; `golden.rs` must cover every version the encoder writes.
3. **A new chunk version must be readable by the previous release** where possible. If it is
   not, say so in `CHANGELOG.md` and gate it on the version field.
4. **Extend, do not reinterpret.** New header fields go in the TLV region, new payload fields
   at the end of a version's layout with their own mode bit or version gate. Reserved bits
   (header bits 7+ of a future version, the 8 reserved header bytes) exist for
   exactly this and must not be reused for something else.
5. **Update this document in the same commit.** It is the freeze: if the format changes and
   this file does not, the file is wrong and the format is not frozen.

---

## 6. Streaming writers (no format change)

The format is unchanged by streaming; this section records *how a writer fills it in* when it
cannot hold the whole input or output, so a reader can tell a valid container from a patched
one. `crate::stream` implements it; the buffer API produces the same bytes.

**The header carries the chunk table, so a writer needs to know the plan first.** The chunk
plan depends only on the input length (`plan_chunks_with`), never on the payload bytes, so a
known length gives a known table size — and therefore a known `header_len` — before a single
byte is encoded. The writer uses that, in order of preference:

1. **Known length + seekable output.** Write a header with the correct lengths, a zeroed chunk
   table and zeroed flags/checksum; write each payload as it is encoded; then seek back once
   and patch the table entries, `flags`, and the header checksum. Only one chunk per worker is
   in memory, so peak memory is independent of the file size. This is the CLI path for regular
   files, and its output is byte-identical to the buffer API.
2. **Known length + non-seekable output (pipe, socket, stdout).** The table cannot be patched,
   so the compressed body is buffered and the header is written once the table is final.
   Bounded by `Control::max_buffered_body` (`DEFAULT_MAX_BUFFERED_BODY` = 256 MiB); past it the
   call returns `Error::TooLarge` rather than emit a body it cannot label.
3. **Unknown length.** Fixed-size chunks at the mode's target size, buffered body, same limit.

Two small exceptions where streaming delegates to the buffer path, because the choice depends
on the data rather than the length:

* **Inputs of 1 MiB or less** use the compact container (`COMPACT_MAX_ORIGINAL` = 1048576),
  whose header length varies with the original size's varint. The maximum buffered input is
  still bounded at 1 MiB; compact is what keeps small web assets from paying a full header.
* **An unrecognised container (passthrough)** is one verbatim chunk with a passthrough header;
  streaming writes it in blocks (seekable) or buffers it within the limit above.

**A caveat, deliberately chosen.** With `-j1` and an input larger than the mode's chunk target,
the buffer API emits one chunk (the single worker gets the whole file), which needs the whole
file in memory. The streaming planner re-tiles at the mode target instead, so that
configuration's bytes differ from the buffer API; every other configuration (including `-j1`
on inputs at or below the target) is byte-identical, and the streaming tests assert it. The
container stays valid and decodes anywhere; it just has more chunks. `IMPLODE_ONE_CHUNK=1`
still forces the single-chunk plan.

**Decode.** A seek-free decoder needs nothing beyond §1.3: the table is in the header and
payloads follow in table order. `decompress_stream` keeps `workers` chunks in flight, checks
the declared output size against `Control::max_expansion_ratio` (default 1 000 000x, because a
legitimate 8 MiB of zeros is a 254-byte container) and `Control::max_output_bytes` (default 0 =
off; hosts should set it) *before* allocating, verifies each chunk's declared size, and
verifies the container checksum as chunks land. It stops at the last declared chunk, so a
writer that appends bytes after the body is caught by the caller comparing the file length
(the CLI does).