# Implode Engine `.vdx` Format Specification

## Overview

The `.vdx` (Voidex) container format is a chunked, dictionary-aware, entropy-coded compression format designed for parallel decode and random access. It prioritizes round-trip correctness above all else.

## File Layout

```
+======================+
|  Fixed Header (40B)  |  magic, version, content_type, mode, flags, sizes, checksum, dict_id
+======================+
|  TLV Extensions      |  variable: pipeline name, source format, encoder version, dict fingerprint
+======================+
|  Chunk Table         |  N × 16B entries: original_offset, original_size, compressed_size
+======================+
|  Chunk 0 Payload     |  variable: entropy streams + metadata
+----------------------+
|  Chunk 1 Payload     |
+----------------------+
|        ...           |
+----------------------+
|  Chunk N-1 Payload   |
+======================+
```

All integers are **little-endian** unless explicitly noted. Checksums are **xxHash64** (not CRC32/SHA-256).

---

## Fixed Header (40 bytes)

| Offset | Size | Field | Description |
|--------|------|-------|-------------|
| 0      | 4    | magic | `0x56 0x44 0x58 0x31` ("VDX1") |
| 4      | 1    | version | Format version = 1 |
| 5      | 1    | content_type | See ContentType enum |
| 6      | 1    | mode | 0=Fast, 1=Balanced, 2=Neutron |
| 7      | 1    | flags | Bitfield (see below) |
| 8      | 8    | original_size | Uncompressed size (u64) |
| 16     | 8    | compressed_size | Total compressed payload size (u64) |
| 24     | 8    | checksum | xxHash64 of original data |
| 32     | 4    | dict_id | Dictionary identifier (0 = none) |
| 36     | 4    | chunk_count | Number of chunks (u32) |

### Flag Bits

| Bit | Name | Description |
|-----|------|-------------|
| 0   | `PASSTHROUGH` | Payload is verbatim original (no compression) |
| 1   | `RAW_STORE` | At least one chunk used raw-store fallback |
| 2   | `LOSSY` | Lossy parameters present |
| 3   | `HAS_DICT` | Dictionary fingerprint TLV present |
| 4-7 | Reserved | Must be zero |

---

## TLV Extensions

Each TLV: `[tag:u16][length:u32][value:bytes]`

| Tag | Name | Value | Required? |
|-----|------|-------|-----------|
| 0x0001 | `LOSSY_PARAMS` | LossyParams (10B) | If LOSSY flag |
| 0x0002 | `PIPELINE` | UTF-8 string | Yes |
| 0x0003 | `SOURCE_FORMAT` | UTF-8 extension | No |
| 0x0004 | `ENCODER` | UTF-8 version string | No |
| 0x0005 | `DICT_FINGERPRINT` | u64 (xxHash64 of dict payload) | If dict used |

### LossyParams (10 bytes, big-endian TLV encoding)

| Offset | Size | Field |
|--------|------|-------|
| 0      | 1    | quality (0-100) |
| 1      | 1    | reserved |
| 2      | 4    | sample_rate_target (Hz) |
| 6      | 4    | reserved |

---

## Chunk Table

Each entry: 16 bytes

| Offset | Size | Field |
|--------|------|-------|
| 0      | 8    | original_offset |
| 8      | 4    | original_size |
| 12     | 4    | compressed_size |

Chunks are independent: each has its own entropy tables, match finder state starts fresh (except dictionary prefix), and can be decoded in parallel.

---

## Chunk Payload Format

```
+======================+
|  Stream Count (u8)   |  Always 5 for v1: Flag, Literal, Length, Offset, Offset-Bits
+======================+
|  Stream 0: Flag      |  varint length + rANS payload
+----------------------+
|  Stream 1: Literal   |  varint length + rANS payload
+----------------------+
|  Stream 2: Length    |  varint length + rANS payload
+----------------------+
|  Stream 3: Offset    |  varint length + rANS payload
+----------------------+
|  Stream 4: Offset-Low|  varint length + rANS payload
+----------------------+
|  Prefilter byte      |  0=None, 1=Delta (little-endian)
+----------------------+
|  Sequence Count      |  varint (u64)
+----------------------+
```

### Stream Order (reverse of production)

The rANS encoder produces symbols **backwards**. Each stream payload is:
```
[final_state:u32be][renorm_bytes...]  (renorm bytes in REVERSE production order)
```
Empty streams have length 0 (no payload bytes).

---

## ContentType Enum

| Value | Name | Pipeline |
|-------|------|----------|
| 0 | Generic | generic |
| 1 | Text | generic |
| 2 | Image | image/v0-identity |
| 3 | Audio | audio/v0-delta |
| 4 | Video | video/v0-identity |
| 5 | Model | model/v0-identity |
| 6 | Archive | generic (passthrough) |

---

## Dictionary Format (`.vdxd`)

```
+======================+
|  Magic "VDXD" (4B)   |
|  Version u16 (2B)    |  = 1
|  Dict ID u32 (4B)    |
|  Reserved u32 (4B)   |
|  Payload Len u32 (4B)|
|  Fingerprint u64 (8B)|  xxHash64(payload)
|  Corpus Bytes u64(8B)|
+======================+
|  Payload (variable)  |
+======================+
```

Built-in dictionaries are stored as **bare payloads** (no header) in the binary via `include_bytes!`.

---

## Sequence Encoding (per chunk)

Each sequence produces one symbol in each of 5 streams:

| Sequence Type | Flag Stream | Literal Stream | Length Stream | Offset Stream | Offset-Low Stream |
|---------------|-------------|----------------|---------------|---------------|-------------------|
| Literal `b`   | `LIT`       | `b`            | —             | —             | —                 |
| Match `len,off` | `MATCH_NEW` | —              | `len_code(len)` | `off_code(off)` | `off_low(off)` |
| Rep0 `len`    | `MATCH_REP0` / `MATCH_REP0_SHORT` | — | `len_code(len)` | — | — |
| Rep1/2/3 `len`| `MATCH_REP1/2/3` | — | `len_code(len)` | — | — |
| LDM `len,off` | `MATCH_LDM` | — | `len_code(len)` | `off_code(off)` | `off_low(off)` |

### Length Codes

- Direct: 3..18 → codes 0..15
- Slots 16..23: base `[19,20,22,26,34,50,82,146]` + extra bits
- Max match: 273 bytes

### Offset Codes

- Low 4 bits always emitted raw
- High bits: `off_base[slot] + extra`
- Slot = `clamp(32 - off.leading_zeros(), 0..6)` (7 contexts)
- Offset alphabet: 224 symbols

---

## Repeat Offset State

4 slots maintained by **both encoder and decoder** in lockstep:
- Slot 0: most recent `NEW` match distance
- Slot 1: previous slot 0
- Slot 2: previous slot 1
- Slot 3: previous slot 2

Updates:
- `NEW(off)`: if not in slots → shift [1,2,3] = [0,1,2], slots[0] = off
- `REP(k)`: move slot `k` to front (MRU)
- `REP0_SHORT` / `REP0`: no slot change
- `LDM`: no slot change

---

## Prefilter

Currently only `Delta` (byte-delta) for audio:
- Applied per-chunk when `ContentPipeline::prefilter()` returns `Filter::Delta`
- Parameter: 1 byte distance (1 = adjacent samples)
- Reversible: `undo(apply(x)) == x`

---

## Validation Rules

1. Magic must be `VDX1`
2. Version must be 1
3. Chunk table must exactly tile the body
4. `sum(chunk.original_size) == header.original_size`
5. `sum(chunk.compressed_size) == header.compressed_size`
6. xxHash64 of decoded data must match header.checksum
6. If dict_id != 0, DICT_FINGERPRINT TLV must match loaded dictionary
7. rANS `expect_end()` must hold for every stream (no trailing garbage)