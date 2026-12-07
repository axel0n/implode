# SEC - Short Echo Compression

[![CI](https://github.com/axel0n/sec/actions/workflows/ci.yml/badge.svg)](https://github.com/axel0n/sec/actions/workflows/ci.yml)

**Recompress an already-compressed archive in one Rust process, without
writing the decompressed payload to disk.**

Naive recompression:

```
old.tar.gz --read--> decompress --write--> temp.tar --read--> compress --write--> new.tar.zst
                                              ^^^^^^^^
                                              intermediate disk write
```

SEC:

```
old.tar.gz --read--> decompressor --RAM pool--> compressor --write--> new.tar.zst
                                     ^^^^^^^^
                                     bounded, reusable buffers
```

The only bytes written to disk are the final archive. On a 5 GiB archive that
avoids 5 GiB of intermediate writes, plus the reads that would follow them.
The decompressor and compressor also run concurrently, so CPU work overlaps.

## Build

```bash
cargo build --release
./target/release/sec --help
```

Install the binary:

```bash
cargo install --path .
```

## Usage

```bash
# tarball transcoding
sec recompress backup.tar.gz -o backup.tar.zst -l 19 --verify

# ZIP entry recompression
sec recompress app.zip -o app-small.zip -c zstd -l 19 --verify

# keep each ZIP entry's existing method, recompress at that method's default
sec recompress app.zip -o app-repacked.zip -c keep

# report the would-be output size without writing anything
sec recompress huge.zip -o ignored.zip -c zstd --dry-run

# inspect
sec inspect app.zip
sec inspect backup.tar.gz --deep
sec codecs
```

JSON output is available on every command with `--json`.

## How it works

| Module | Responsibility |
|---|---|
| `src/pool.rs` | Fixed-capacity pool of `Vec<u8>` buffers. `acquire()` blocks when exhausted, providing backpressure. |
| `src/pipeline.rs` | One producer thread decompresses into pooled buffers; the caller compresses and writes them. |
| `src/codec.rs` | Streaming gzip, bzip2, xz, lzma, zstd and brotli readers/writers. |
| `src/streams.rs` | Single-stream transcoding (`.tar.gz` -> `.tar.zst`). The tar bytes are never parsed or materialised. |
| `src/zipx.rs` | ZIP entry-by-entry transcode with metadata preservation. |
| `src/sink.rs` | Real-file output and a seekable counting sink for `--dry-run`. |
| `src/archive.rs` | Magic-byte detection, path safety, dispatch, verification. |

Memory is bounded by `--pool-mb` and `--chunk-kb`. It does not grow with
archive size: at most `pool_mb` of payload buffers exist at once. When the pool
is empty the producer blocks, so a fast decompressor cannot outrun a slow disk.

## Supported codecs

| Codec | Stream files | ZIP entries | Default level |
|---|---|---|---|
| `store` | yes (plain `.tar`) | yes | - |
| `gzip` | `.gz`, `.tgz`, `.gzip` | no | 9 |
| `deflate` | no (use `gzip`) | yes | 9 |
| `bzip2` | `.bz2`, `.tbz2` | yes | 9 |
| `xz` | `.xz`, `.txz` | yes | 6 |
| `lzma` | `.lzma` | read; written as XZ | 6 |
| `zstd` | `.zst`, `.zstd` | yes | 12 |
| `brotli` | `.br`, `.brotli` | no | 9 |

`--codec auto` infers the output codec from the output extension. For ZIP
inputs it means `keep`: each entry keeps its method and is recompressed at that
method's default level.

The Rust `zip` crate can decode LZMA entries but cannot encode them; `keep`
rewrites LZMA entries as XZ, which is lossless.

## Benchmark

Criterion is used to compare SEC against the naive two-step path on a 32 MiB
payload (zstd level 6, 64 MiB pool, 1 MiB chunks):

```bash
cargo bench --bench recompress
```

Measured on this Windows machine:

| Scenario | Naive temp file | SEC RAM pipeline | Speedup |
|---|---:|---:|---:|
| warm page cache | 50.94 ms (633 MiB/s) | 24.40 ms (1290 MiB/s) | **2.09x** |
| intermediate `fsync` | 74.80 ms (431 MiB/s) | 24.30 ms (1296 MiB/s) | **3.08x** |

The `fsync` group flushes the intermediate temp file to stable storage before
reading it back; both paths also sync the final output, so the comparison is
fair. The warm-cache group already shows a 2x win because the naive path still
copies the payload through the filesystem, while SEC's codecs run concurrently.

So it is not useless: it removes a full write+read of the payload and roughly
halves wall time in this test. The advantage grows when the intermediate file
does not fit in page cache or when storage is slow.

## Guarantees and safety

- **No intermediate payload file.** The library never calls `tempfile`; tests
  assert that only the source and destination exist after a run.
- **Bounded RAM.** `--pool-mb` is a soft cap; at least two chunks are allowed
  so the pipeline can always move.
- **Bounded disk writes.** Only the final archive is written; `--dry-run`
  writes zero bytes.
- **Input is never modified.** Input and output must differ; an existing output
  requires `--force`.
- **Failures leave no fake archive.** A partially written output is deleted.
- **Verification.** `--verify` re-reads the output and checks CRC/size for
  streams, or reads every ZIP entry for CRC validation.
- **Metadata.** ZIP names, UTF-8 flags, timestamps, permissions, comments and
  safe extra fields are preserved; archive comments are preserved.
- **Reproducible gzip.** gzip output uses `mtime=0`.

## Library API

```rust
use sec::{recompress, RecompressOptions};

let stats = recompress(
    "backup.tar.gz",
    "backup.tar.zst",
    &RecompressOptions {
        codec: "zstd".into(),
        level: Some(19),
        pool_mb: 128.0,
        chunk_kb: 1024,
        verify: true,
        ..Default::default()
    },
)?;

println!("{}", stats.summary());
println!("avoided {} bytes of intermediate writes", stats.intermediate_bytes_avoided());
```

`RunStats` includes payload bytes, intermediate bytes avoided, naive versus
actual disk writes, peak pool memory, chunks, duration and throughput.

## Tests

```bash
cargo test
```

The suite covers every stream codec, multi-buffer streaming, ZIP metadata and
contents, keep-mode method preservation, dry runs, overwrite protection,
verification and CLI JSON output.

## Limitations

- SEC changes compression, not container type. It will not turn ZIP into tar or
  vice versa.
- ZIP entries using methods the `zip` crate cannot decode are reported with an
  explicit error rather than skipped.
- ZIP zstd output requires the `zip` crate's `zstd` feature (enabled by
  default in this crate).
- Brotli is stream-only; ZIP has no standard brotli method.
- gzip output does not preserve the original gzip timestamp (`mtime=0`).
