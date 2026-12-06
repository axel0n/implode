//! Back-compatibility anchors: chunk files written by every historical chunk-format
//! version must still decode after the encoder moves on. The `.vdx`/`.bin` pairs
//! in `data/` were produced by the v1/v2/v3/v4 encoders respectively (balanced,
//! level 0; v2+ share `fixture.bin`, v1 has its own larger input), plus a v5
//! filter-exercising pair (`fixture_num`) and a v6 transpose pair (same input).
//! If any test here ever fails, a format change broke the wire-compat invariant
//! — revert, don't "fix" the test.
//!
//! Version coverage:
//! - v1: five streams, one length model, legacy length ladder + legacy lit partition.
//! - v2: six streams (split rep lengths), legacy ladder + legacy partition.
//! - v3: v2 streams + extended direct length codes (64 direct + 7 slots).
//! - v4: v3 streams + class-partitioned literal contexts.
//! - v5: v4 streams + fixed-width-numbers prefilter (filter tag + strict undo).
//! - v6: v5 streams + pad-then-transpose line filter (tag 3: width/stride/head).
//! - v7: v6 streams + direct long lengths (codes 70..=116 for 227..=273).
//! - v8: v7 streams + per-context Huffman literal tables (when smaller than rANS).
//! - v9: v8 + modes byte; flag stream may use an order-1 (previous-flag) context.
//! - v10: v9 + adaptive binary literal coder (LZMA-style range coder, no tables).
//! - v11: v10 + matched-literal context. v12: v11 + adaptive length/offset streams.
//! - v13: v12 + richer exact-previous-byte adaptive literal context (mode bit 5).
//! - v14: v13 + mixed-order adaptive literal model (class+exact blended, mode bit 6).

use implode_core::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use implode_core::Mode;

/// v1balanced.vdx was encoded with single-length-stream chunks (version byte 1).
/// Current decoders must read it exactly.
#[test]
fn version_1_file_still_decodes() {
    let file = include_bytes!("data/v1balanced.vdx");
    let want = include_bytes!("data/v1balanced.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v1 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v1 round trip diverged");
}

/// v2balanced.vdx exercises the split-length-stream gate (two length tables).
#[test]
fn version_2_file_still_decodes() {
    let file = include_bytes!("data/v2balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v2 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v2 round trip diverged");
}

/// v3balanced.vdx exercises the extended length ladder gate (64 direct codes).
#[test]
fn version_3_file_still_decodes() {
    let file = include_bytes!("data/v3balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v3 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v3 round trip diverged");
}

/// v4balanced.vdx exercises the class-partition literal gate (and the current
/// encoder round-trips its own output, belt and suspenders with `verify`).
#[test]
fn version_4_file_still_decodes() {
    let file = include_bytes!("data/v4balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v4 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v4 round trip diverged");
}

/// v5balanced_num.vdx exercises the fixed-width-numbers prefilter gate: its input
/// is line-numbered (the gate fires), so decode must apply marker unpadding.
/// Generated with verify-on by the v5 encoder.
#[test]
fn version_5_filtered_file_still_decodes() {
    let file = include_bytes!("data/v5balanced_num.vdx");
    let want = include_bytes!("data/fixture_num.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v5 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v5 round trip diverged");
}

/// v6balanced_num.vdx exercises the pad-then-transpose filter gate: same
/// line-numbered input as v5, but uniform line structure upgrades to tag 3,
/// so decode must untranspose then unpad. Generated with verify-on by the v6
/// encoder.
#[test]
fn version_6_filtered_file_still_decodes() {
    let file = include_bytes!("data/v6balanced_num.vdx");
    let want = include_bytes!("data/fixture_num.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v6 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v6 round trip diverged");
}

/// v7balanced_rep.vdx exercises the extended direct-long length ladder: its
/// repetitive input produces capped-maximum (273 B) matches that v6 codes
/// through the code-70 slot + 6 raw extra bits, so decode must read v7 direct
/// codes 70..=116. Generated with verify-on by the v7 encoder.
#[test]
fn version_7_file_still_decodes() {
    let file = include_bytes!("data/v7balanced_rep.vdx");
    let want = include_bytes!("data/fixture_rep.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v7 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v7 round trip diverged");
}

/// v8balanced_rep.vdx exercises the Huffman-literal gate (chunk version 8): the
/// literal stream is per-context Huffman tables instead of rANS literal models,
/// so decode must rebuild the codecs from the on-wire code lengths and decode the
/// bit stream. Generated with verify-on by the v8 encoder.
#[test]
fn version_8_huffman_literals_still_decode() {
    let file = include_bytes!("data/v8balanced_rep.vdx");
    let want = include_bytes!("data/fixture_rep.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v8 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v8 round trip diverged");
}

/// v9balanced_text256k.vdx exercises the order-1 flag context (chunk version 9):
/// flags are coded under a per-previous-flag model, so decode must read the flag
/// model set and track the previous flag. Generated with verify-on by the v9
/// encoder on a 256 KiB text prefix.
#[test]
fn version_9_order1_flags_still_decode() {
    let file = include_bytes!("data/v9balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v9 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v9 round trip diverged");
}

/// v10balanced_text256k.vdx exercises the adaptive binary literal coder (chunk
/// version 10, LZMA-style range coder): the literal stream is bit-coded under an
/// adaptive context model and no literal tables are transmitted, so decode must
/// rebuild the model from scratch and range-decode each literal. Generated with
/// verify-on by the v10 encoder on a 256 KiB text prefix.
#[test]
fn version_10_adaptive_literals_still_decode() {
    let file = include_bytes!("data/v10balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v10 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v10 round trip diverged");
}

/// v12balanced_text256k.vdx exercises the adaptive length and offset streams
/// (chunk version 12): those streams are range-coded under adaptive bit-tree models
/// (no tables), alongside adaptive literals and order-1 flags. Generated with
/// verify-on by the v12 encoder on a 256 KiB text prefix.
#[test]
fn version_12_adaptive_len_off_still_decode() {
    let file = include_bytes!("data/v12balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v12 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v12 round trip diverged");
}

/// cm_hadron_text256k.vdx is a Hadron chunk stored with the kzx CM backend (tag 2).
/// It pins kzx's byte format: a kzx upgrade that changes it fails here, not in the field.
#[test]
fn hadron_cm_file_still_decodes() {
    let file = include_bytes!("data/cm_hadron_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("cm decode");
    assert_eq!(back.as_slice(), want.as_slice(), "cm round trip diverged");
}

/// fast_neutron_text256k.vdx pins the `--fast-decode` chunk format (`Backend::Fast`:
/// clustered-context Huffman literals, Huffman sequences). Made with
/// `implode compress -m neutron --fast-decode --no-metadata`.
#[test]
fn fast_decode_file_still_decodes() {
    let file = include_bytes!("data/fast_neutron_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("fast decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "fast-decode round trip diverged"
    );
}

/// v13balanced_text512k.vdx exercises the richer exact-previous-byte adaptive literal
/// context (chunk version 13, mode bit 5), on top of all the v12 adaptive streams.
/// Generated with verify-on by the v13 encoder on a 512 KiB text prefix.
#[test]
fn version_13_exact_literal_context_still_decode() {
    let file = include_bytes!("data/v13balanced_text512k.vdx");
    let want = include_bytes!("data/fixture_text512k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v13 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v13 round trip diverged");
}

/// v14balanced_text512k.vdx exercises the mixed-order adaptive literal model (chunk
/// version 14, mode bit 6): the class and exact contexts are blended per bit. Generated
/// with verify-on by the v14 encoder on a 512 KiB text prefix.
#[test]
fn version_14_mixed_literals_still_decode() {
    let file = include_bytes!("data/v14balanced_text512k.vdx");
    let want = include_bytes!("data/fixture_text512k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v14 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v14 round trip diverged");
}

/// v18balanced_owid1m.vdx exercises the v18 match-length context on the adaptive
/// length/offset models. `fixture_owid1m.bin` is a 1 MiB prefix of the pinned
/// `owid-energy.csv`; this chunk chooses v18 because the context wins its trial.
/// The same encode is repeated in the test so the *encoder* path (not just decoding
/// the stored artifact) is covered.
#[test]
fn version_18_len_ctx_round_trips() {
    let want = include_bytes!("data/fixture_owid1m.bin");
    let file = include_bytes!("data/v18balanced_owid1m.vdx");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v18 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v18 golden diverged");

    let mut o = CompressOptions::new(Mode::Balanced, 4);
    o.threads = 1;
    o.verify = false;
    // Keep the full header: the assertions below read fixed header offsets, and the
    // compact `vx` form (eligible at 1 MiB) does not carry a chunk table.
    o.source_mtime = Some(0);
    let (fresh, _) = compress(want, &o).expect("v18 encode");
    let hlen = u16::from_le_bytes([fresh[10], fresh[11]]) as usize;
    // v25 carries the length-context variant in the low ext bits instead.
    let ctx = if fresh[hlen + 1] == 25 {
        fresh[hlen + 3] & 3
    } else {
        fresh[hlen + 1] - 22
    };
    assert_eq!(ctx, 1, "expected the v18-equivalent v23 context to win");
    let (back, _) = decompress(&fresh, &DecompressOptions::default()).expect("v18 re-decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v18 fresh encode diverged"
    );
}

/// v19balanced_github.vdx exercises the three-class (short/medium/long) v19 context.
/// The same encode is repeated so the encoder path is covered.
#[test]
fn version_19_three_class_ctx_round_trips() {
    let want = include_bytes!("data/fixture_github.json");
    let file = include_bytes!("data/v19balanced_github.vdx");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v19 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v19 golden diverged");

    let mut o = CompressOptions::new(Mode::Balanced, 4);
    o.threads = 1;
    o.verify = false;
    // Keep the full header; see the v18 test above.
    o.source_mtime = Some(0);
    let (fresh, _) = compress(want, &o).expect("v19 encode");
    let hlen = u16::from_le_bytes([fresh[10], fresh[11]]) as usize;
    // v25 carries the length-context variant in the low ext bits instead.
    let ctx = if fresh[hlen + 1] == 25 {
        fresh[hlen + 3] & 3
    } else {
        fresh[hlen + 1] - 22
    };
    assert_eq!(ctx, 2, "expected the v19-equivalent v24 context to win");
    let (back, _) = decompress(&fresh, &DecompressOptions::default()).expect("v19 re-decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v19 fresh encode diverged"
    );
}

/// v25balanced_github.vdx pins chunk v25: the ext byte (bit 5) with the literal-run /
/// flag-pair flag contexts. A fresh encode must still choose them. (owid1m no longer
/// does: the tag-80 numeric delta filter changes its token mix.)
#[test]
fn version_25_flag_ctx_round_trips() {
    let want = include_bytes!("data/fixture_github.json");
    let file = include_bytes!("data/v25balanced_github.vdx");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v25 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v25 golden diverged");

    let mut o = CompressOptions::new(Mode::Balanced, 4);
    o.threads = 1;
    o.verify = false;
    o.source_mtime = Some(0);
    let (fresh, _) = compress(want, &o).expect("v25 encode");
    let hlen = u16::from_le_bytes([fresh[10], fresh[11]]) as usize;
    assert_eq!(fresh[hlen + 1], 25, "expected chunk v25");
    assert_ne!(
        fresh[hlen + 3] & 0x20,
        0,
        "expected the v25 flag context to win"
    );
    let (back, _) = decompress(&fresh, &DecompressOptions::default()).expect("v25 re-decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v25 fresh encode diverged"
    );
}

/// v20fse_text256k.vdx pins the experimental tANS/FSE literal backend (backend tag 5,
/// chunk v20). It is forced by `IMPLODE_LIT_FSE=1` and is not the default; the test only
/// checks that the decoder path stays valid.
#[test]
fn version_20_fse_literals_still_decode() {
    let file = include_bytes!("data/v20fse_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v20 FSE decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v20 FSE round trip diverged"
    );
}

/// v21fseblocks_text256k.vdx pins block-adaptive FSE literals (backend tag 6, chunk
/// v21). Forced by `IMPLODE_LIT_FSE=blocks`; not the default.
#[test]
fn version_21_block_fse_literals_still_decode() {
    let file = include_bytes!("data/v21fseblocks_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v21 block FSE decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v21 block FSE round trip diverged"
    );
}

/// v25neutron_text256k.vdx pins chunk v25: the extension byte after the modes byte and
/// the count-adaptive 3-mix literal model (`entropy::litmix::CountLit3`).
#[test]
fn version_25_count_literals_still_decode() {
    let file = include_bytes!("data/v25neutron_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v25 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v25 round trip diverged");
}

/// v25sparse_owid1m.vdx: chunk v25 on CSV, where the count model's first context is
/// chosen per chunk among class / sparse kinds (ext bits 3-4, lab idea 7).
#[test]
fn version_25_sparse_literals_still_decode() {
    let file = include_bytes!("data/v25sparse_owid1m.vdx");
    let want = include_bytes!("data/fixture_owid1m.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v25 sparse decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v25 sparse round trip diverged"
    );
}

/// container_v1_full.vdx anchors the *container* generation 1 layout (56-byte
/// fixed header + TLV + chunk table, version field 1): format generation 2
/// readers must still accept it. Frozen with the last v1-writing encoder
/// (balanced, `--dict none`); the payload is `fixture.bin`.
#[test]
fn x86ex_filter_file_still_decodes() {
    // Filter tag 90 (`X86Ex`, flags CALL|RIP|TABLE): range-checked E8/E9 and
    // RIP-relative conversion plus a delta-coded `.pdata`-style table, on a
    // synthetic x64-like input (neutron, `--no-metadata`).
    let file = include_bytes!("data/v24_x86ex_neutron.vdx");
    let want = include_bytes!("data/fixture_x86ex.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("x86ex decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "x86ex round trip diverged"
    );
}

#[test]
fn container_v1_full_header_still_decodes() {
    let file = include_bytes!("data/container_v1_full.vdx");
    assert_eq!(&file[0..4], b"VDX1");
    assert_eq!(u16::from_le_bytes([file[4], file[5]]), 1);
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v1 container decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "v1 container round trip diverged"
    );
}

/// v25neutron_numdelta_owid1m.vdx pins the numeric column delta filter (tag 80:
/// per-column delta orders, then the CSV transpose) on the 1 MiB owid prefix.
/// Made with `implode compress -m neutron --no-metadata`.
#[test]
fn num_delta_filter_file_still_decodes() {
    let file = include_bytes!("data/v25neutron_numdelta_owid1m.vdx");
    let want = include_bytes!("data/fixture_owid1m.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("tag 80 decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "tag 80 round trip diverged"
    );
}

/// Chunk v25 ext bit 6 (record offsets) on synthetic 270-byte weather-style records.
/// Made with `implode compress -m neutron --no-metadata`.
#[test]
fn record_offsets_file_still_decodes() {
    let file = include_bytes!("data/v25neutron_records_324k.vdx");
    let want = include_bytes!("data/fixture_records324k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("ext bit 6 decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "ext bit 6 round trip diverged"
    );
}

/// Tags 150 (timestamp delta) + 151 (log template), stacked, on a synthetic log.
#[test]
fn ts_delta_log_template_file_still_decodes() {
    let file = include_bytes!("data/v25neutron_tslog_200k.vdx");
    let want = include_bytes!("data/fixture_log200k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("tag 150/151 decode");
    assert_eq!(
        back.as_slice(),
        want.as_slice(),
        "tag 150/151 round trip diverged"
    );
}
