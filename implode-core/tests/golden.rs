//! Back-compatibility anchor: a chunk file written by chunk-format version 1 must
//! still decode after the encoder moves on. The `.vdx`/`.bin` pair in `data/`
//! was produced by the v1 encoder; if this test ever fails, a format change
//! broke the wire-compat invariant — revert, don't "fix" the test.

use implode_core::parallel::{decompress, DecompressOptions};

/// v1balanced.vdx was encoded with single-length-stream chunks (version byte 1).
/// Current decoders must read it exactly.
#[test]
fn version_1_file_still_decodes() {
    let file = include_bytes!("data/v1balanced.vdx");
    let want = include_bytes!("data/v1balanced.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v1 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v1 round trip diverged");
}
