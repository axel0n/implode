use implode_core::format::{Header, CHUNK_ENTRY_LEN, FIXED_HEADER_LEN};
use implode_core::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use implode_core::stream::{compress_stream_to_vec, decompress_stream, Control};
use implode_core::{Error, Mode};

fn pack(bytes: &[u8]) -> Vec<u8> {
    let opts = CompressOptions {
        threads: 1,
        verify: false,
        source_mtime: Some(0),
        ..Default::default()
    };
    compress(bytes, &opts).expect("compress").0
}

fn unpack(file: &[u8]) -> implode_core::Result<Vec<u8>> {
    decompress(
        file,
        &DecompressOptions {
            threads: 1,
            ..Default::default()
        },
    )
    .map(|(v, _)| v)
}

fn round_trip(bytes: &[u8], what: &str) {
    let packed = pack(bytes);
    let back = unpack(&packed).unwrap_or_else(|e| panic!("{what}: decode failed: {e}"));
    assert_eq!(back, bytes, "{what}: round trip changed the bytes");
}

fn noise(n: usize) -> Vec<u8> {
    let mut s = 0x1234_5678_9abc_def0u64;
    (0..n)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as u8
        })
        .collect()
}

fn archives() -> Vec<(String, Vec<u8>)> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/archives");
    let mut out = Vec::new();
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("tests/data/archives: run the fixture generator; see the test header")
        .flatten()
        .map(|e| e.path())
        .collect();
    names.sort();
    for p in names {
        let b = std::fs::read(&p).expect("read fixture");
        out.push((p.file_name().unwrap().to_string_lossy().into_owned(), b));
    }
    assert!(!out.is_empty(), "no archive fixtures found");
    out
}

#[test]
fn archives_round_trip_as_opaque_bytes() {
    for (name, bytes) in archives() {
        round_trip(&bytes, &name);
        for eighths in 1..8 {
            let n = bytes.len() * eighths / 8;
            round_trip(&bytes[..n], &format!("{name} truncated to {n}"));
            round_trip(&bytes[n..], &format!("{name} without its first {n}"));
        }
        for at in [0, bytes.len() / 2, bytes.len() - 1] {
            let mut bad = bytes.clone();
            bad[at] ^= 0x5A;
            round_trip(&bad, &format!("{name} with byte {at} flipped"));
        }
    }
}

#[test]
fn bombs_are_not_expanded_by_compression() {
    let mut found = 0;
    for (name, bytes) in archives() {
        if !name.starts_with("bomb") {
            continue;
        }
        found += 1;
        let packed = pack(&bytes);
        assert!(
            packed.len() <= bytes.len() + 1024,
            "{name}: {} bytes of archive produced {} bytes of container",
            bytes.len(),
            packed.len()
        );
        assert_eq!(unpack(&packed).unwrap(), bytes, "{name}");
        round_trip(&bytes, &name);
    }
    assert_eq!(found, 3, "expected bomb.gz, bomb.xz and bomb.zip fixtures");
}

#[test]
fn container_stores_no_input_name() {
    let data = b"payload whose name must not leak into the container".repeat(64);
    let evil = "../../../../etc/passwd";
    let a = compress(
        &data,
        &CompressOptions {
            threads: 1,
            verify: false,
            name: evil.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .0;
    let needle = evil.as_bytes();
    assert!(
        !a.windows(needle.len()).any(|w| w == needle),
        "the input name is stored in the container"
    );
    for part in [b"etc/passwd".as_slice(), b"../../".as_slice()] {
        assert!(
            !a.windows(part.len()).any(|w| w == part),
            "a path fragment reached the container"
        );
    }
    let b = compress(
        &data,
        &CompressOptions {
            threads: 1,
            verify: false,
            name: "innocent.txt".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .0;
    assert_eq!(unpack(&a).unwrap(), data);
    assert_eq!(unpack(&b).unwrap(), data);
}

#[test]
fn truncated_container_is_an_error_not_a_panic() {
    let data = noise(64 * 1024);
    let packed = pack(&data);
    assert!(
        packed.len() > FIXED_HEADER_LEN + CHUNK_ENTRY_LEN,
        "need a real container"
    );
    for n in 0..packed.len() {
        if let Ok(v) = unpack(&packed[..n]) {
            panic!("a {n}-byte prefix decoded to {} bytes", v.len())
        }
    }
    let mut extra = packed.clone();
    extra.push(0);
    assert!(unpack(&extra).is_err(), "trailing garbage accepted");
}

#[test]
fn declared_size_bombs_are_errors() {
    let data = noise(64 * 1024);
    let packed = pack(&data);
    let (header, _) = Header::from_bytes(&packed).unwrap();
    let n_chunks = header.chunks.len();
    let tlv_at = Header::FIXED_LAYOUT
        .iter()
        .find(|(n, _, _)| *n == "tlv_len")
        .unwrap()
        .1;
    let tlv_len = u32::from_le_bytes(packed[tlv_at..tlv_at + 4].try_into().unwrap()) as usize;
    let table_start = FIXED_HEADER_LEN + tlv_len;

    let mut evil = packed.clone();
    evil[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(
        unpack(&evil).is_err(),
        "a 2^64-1 original size was accepted"
    );

    for i in 0..n_chunks {
        let mut evil = packed.clone();
        let at = table_start + i * CHUNK_ENTRY_LEN + 8;
        evil[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(
            unpack(&evil).is_err(),
            "chunk {i} claiming 4 GiB was accepted"
        );
    }

    let last = table_start + (n_chunks - 1) * CHUNK_ENTRY_LEN + 12;
    let mut evil = packed.clone();
    evil[last..last + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(
        unpack(&evil).is_err(),
        "a chunk claiming the whole address space was accepted"
    );

    for i in 0..n_chunks {
        let mut evil = packed.clone();
        let at = table_start + i * CHUNK_ENTRY_LEN + 8;
        evil[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
        assert!(
            unpack(&evil).is_err(),
            "chunk {i} claiming 1 byte was accepted"
        );
    }
}

#[test]
fn arbitrary_bytes_are_lossless_in_every_mode() {
    for bytes in [
        vec![],
        vec![0u8],
        b"\xff".to_vec(),
        noise(1),
        noise(4096),
        vec![0u8; 4096],
    ] {
        for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
            let opts = CompressOptions {
                mode,
                threads: 1,
                verify: false,
                ..Default::default()
            };
            let packed = compress(&bytes, &opts).expect("compress").0;
            let back = decompress(
                &packed,
                &DecompressOptions {
                    threads: 1,
                    ..Default::default()
                },
            )
            .expect("decompress")
            .0;
            assert_eq!(back, bytes, "{mode:?} changed {} bytes", bytes.len());
        }
    }
}

#[test]
fn stream_path_recompresses_an_archive_without_staging_files() {
    let all = archives();
    let mut picked: Vec<_> = all
        .iter()
        .filter(|(n, _)| n == "sample.zip" || n == "bomb.xz")
        .cloned()
        .collect();
    assert_eq!(picked.len(), 2, "expected sample.zip and bomb.xz fixtures");
    picked.dedup();
    for (name, bytes) in picked {
        let opts = CompressOptions {
            threads: 1,
            verify: false,
            name: "archive.bin".into(),
            ..Default::default()
        };
        let (first, rep) =
            compress_stream_to_vec(&bytes, &opts, &mut Control::new()).expect("stream compress");
        assert_eq!(rep.original_size, bytes.len());

        let mut back = Vec::new();
        let drep = decompress_stream(&first[..], &mut back, &mut Control::new())
            .unwrap_or_else(|e| panic!("{name}: stream decode failed: {e}"));
        assert_eq!(back, bytes, "{name}: stream decode changed the bytes");
        assert_eq!(drep.original_size, bytes.len() as u64, "{name}");
        assert!(drep.checksum_verified, "{name}: checksum was not checked");
        assert!(
            back.capacity() <= bytes.len() + (4 << 20),
            "{name}: decode overshot"
        );

        let (second, _) =
            compress_stream_to_vec(&back, &opts, &mut Control::new()).expect("recompress");
        let mut again = Vec::new();
        decompress_stream(&second[..], &mut again, &mut Control::new())
            .expect("decode recompressed");
        assert_eq!(
            again, bytes,
            "{name}: recompressed round trip changed the bytes"
        );

        for eighths in 1..8 {
            let n = first.len() * eighths / 8;
            let mut sink = Vec::new();
            assert!(
                decompress_stream(&first[..n], &mut sink, &mut Control::new()).is_err(),
                "{name}: container truncated to {n} bytes was accepted"
            );
        }
    }
}

#[test]
fn stream_decoder_rejects_size_bombs_before_allocating() {
    let data = noise(64 * 1024);
    let packed = pack(&data);
    let (header, _) = Header::from_bytes(&packed).unwrap();
    assert_eq!(header.chunks.len(), 1, "64 KiB should be one chunk");
    let tlv_at = Header::FIXED_LAYOUT
        .iter()
        .find(|(n, _, _)| *n == "tlv_len")
        .unwrap()
        .1;
    let tlv_len = u32::from_le_bytes(packed[tlv_at..tlv_at + 4].try_into().unwrap()) as usize;
    let table_start = FIXED_HEADER_LEN + tlv_len;
    let size_at = table_start + 8;

    let mut evil = packed.clone();
    evil[16..24].copy_from_slice(&(u32::MAX as u64).to_le_bytes());
    evil[size_at..size_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut sink = Vec::new();
    let err = decompress_stream(&evil[..], &mut sink, &mut Control::new()).unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");
    assert!(
        sink.is_empty(),
        "output was written before the limits were checked"
    );

    let mut ctl = Control::new();
    ctl.max_output_bytes = 1 << 20;
    let err = decompress_stream(&evil[..], &mut sink, &mut ctl).unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");
    let mut ctl = Control::new();
    ctl.max_output_bytes = 1024;
    let err = decompress_stream(&packed[..], &mut sink, &mut ctl).unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");

    let zeros = vec![0u8; 8 << 20];
    let packed_zeros = pack(&zeros);
    let mut out = Vec::new();
    decompress_stream(&packed_zeros[..], &mut out, &mut Control::new())
        .expect("a legitimate high-ratio container was refused");
    assert_eq!(out.len(), zeros.len());
}
