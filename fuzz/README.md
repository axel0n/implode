# Fuzzing the `.vdx` readers

Two targets, one per reader:

| target | entry point | oracle |
| --- | --- | --- |
| `decode_container` | `implode_core::parallel::decompress` | single-thread and multi-thread decode agree, byte for byte and counter for counter |
| `decode_chunk` | `implode_core::pipeline::generic::decode_chunk` | the metadata split (`decode_chunk_with(.., true)`) agrees with the inline loop, `Ok`/`Err` included |

Both seed from the golden containers in `implode-core/tests/data` (chunk versions 1..15) plus
containers and bare chunk payloads compressed at run time, so the current encoder's output is
in the corpus too. A corrupt input must come back as `Err`: a panic, an abort, a hang, or an
allocation driven by a size field in the input is a bug.

## Running

```sh
cargo install cargo-fuzz          # once; needs a nightly toolchain
cargo +nightly fuzz run decode_container
cargo +nightly fuzz run decode_chunk
```

## Without cargo-fuzz

`cargo-fuzz` needs nightly plus an install. The stable equivalent, with the same seeds and a
deterministic mutation set (bit flips, byte writes, truncation, `0x00`/`0xFF` runs, huge
little-endian size fields, sibling splices, appends, deletions) is:

```sh
cargo run --release -p implode-core --example fuzz_decode -- 600
```

It prints cases/second, the outcome tally for each reader, the largest output it saw (a proxy
for allocation that follows the input), and the slowest case. Exit code 1 if anything
panicked. `--dump <n>` writes the n-th case to a file for a regression test.
