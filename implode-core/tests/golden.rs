use implode_core::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use implode_core::Mode;

#[test]
fn version_1_file_still_decodes() {
    let file = include_bytes!("data/v1balanced.vdx");
    let want = include_bytes!("data/v1balanced.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v1 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v1 round trip diverged");
}

#[test]
fn version_2_file_still_decodes() {
    let file = include_bytes!("data/v2balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v2 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v2 round trip diverged");
}

#[test]
fn version_3_file_still_decodes() {
    let file = include_bytes!("data/v3balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v3 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v3 round trip diverged");
}

#[test]
fn version_4_file_still_decodes() {
    let file = include_bytes!("data/v4balanced.vdx");
    let want = include_bytes!("data/fixture.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v4 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v4 round trip diverged");
}

#[test]
fn version_5_filtered_file_still_decodes() {
    let file = include_bytes!("data/v5balanced_num.vdx");
    let want = include_bytes!("data/fixture_num.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v5 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v5 round trip diverged");
}

#[test]
fn version_6_filtered_file_still_decodes() {
    let file = include_bytes!("data/v6balanced_num.vdx");
    let want = include_bytes!("data/fixture_num.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v6 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v6 round trip diverged");
}

#[test]
fn version_7_file_still_decodes() {
    let file = include_bytes!("data/v7balanced_rep.vdx");
    let want = include_bytes!("data/fixture_rep.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v7 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v7 round trip diverged");
}

#[test]
fn version_8_huffman_literals_still_decode() {
    let file = include_bytes!("data/v8balanced_rep.vdx");
    let want = include_bytes!("data/fixture_rep.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v8 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v8 round trip diverged");
}

#[test]
fn version_9_order1_flags_still_decode() {
    let file = include_bytes!("data/v9balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v9 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v9 round trip diverged");
}

#[test]
fn version_10_adaptive_literals_still_decode() {
    let file = include_bytes!("data/v10balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v10 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v10 round trip diverged");
}

#[test]
fn version_12_adaptive_len_off_still_decode() {
    let file = include_bytes!("data/v12balanced_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v12 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v12 round trip diverged");
}

#[test]
fn hadron_cm_file_still_decodes() {
    let file = include_bytes!("data/cm_hadron_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("cm decode");
    assert_eq!(back.as_slice(), want.as_slice(), "cm round trip diverged");
}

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

#[test]
fn version_13_exact_literal_context_still_decode() {
    let file = include_bytes!("data/v13balanced_text512k.vdx");
    let want = include_bytes!("data/fixture_text512k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v13 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v13 round trip diverged");
}

#[test]
fn version_14_mixed_literals_still_decode() {
    let file = include_bytes!("data/v14balanced_text512k.vdx");
    let want = include_bytes!("data/fixture_text512k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v14 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v14 round trip diverged");
}

#[test]
fn version_18_len_ctx_round_trips() {
    let want = include_bytes!("data/fixture_owid1m.bin");
    let file = include_bytes!("data/v18balanced_owid1m.vdx");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v18 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v18 golden diverged");

    let mut o = CompressOptions::new(Mode::Balanced, 4);
    o.threads = 1;
    o.verify = false;
    o.source_mtime = Some(0);
    let (fresh, _) = compress(want, &o).expect("v18 encode");
    let hlen = u16::from_le_bytes([fresh[10], fresh[11]]) as usize;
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

#[test]
fn version_19_three_class_ctx_round_trips() {
    let want = include_bytes!("data/fixture_github.json");
    let file = include_bytes!("data/v19balanced_github.vdx");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v19 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v19 golden diverged");

    let mut o = CompressOptions::new(Mode::Balanced, 4);
    o.threads = 1;
    o.verify = false;
    o.source_mtime = Some(0);
    let (fresh, _) = compress(want, &o).expect("v19 encode");
    let hlen = u16::from_le_bytes([fresh[10], fresh[11]]) as usize;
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

#[test]
fn version_25_count_literals_still_decode() {
    let file = include_bytes!("data/v25neutron_text256k.vdx");
    let want = include_bytes!("data/fixture_text256k.bin");
    let (back, _) = decompress(file, &DecompressOptions::default()).expect("v25 decode");
    assert_eq!(back.as_slice(), want.as_slice(), "v25 round trip diverged");
}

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

#[test]
fn x86ex_filter_file_still_decodes() {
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
