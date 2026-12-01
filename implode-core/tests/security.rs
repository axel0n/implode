//! SEC: the container as adversarial input, and archives as opaque bytes.
//!
//! Two questions, and they have different answers:
//!
//! * **Archives.** The engine never parses gzip, zip, tar, 7z, bzip2 or xz - it compresses
//!   them as bytes. So a "corrupt archive" is not a codec problem: every truncation, every
//!   flip, and every size that decompresses to gigabytes (a zip bomb) is just an input byte
//!   string that must come back exactly. That is asserted here for real archives, for
//!   corruptions of them, and for bombs (5 MiB of zeros behind 892 bytes of xz). Deciding
//!   what to *do* with a bomb is the host application's job, because only the host knows
//!   whether the expansion is wanted.
//! * **The container itself.** `.vdx` is the only format this crate parses, so it is the only
//!   place hostile structure reaches the decoder. A `.vdx` holds no file names and no paths
//!   (only lengths, offsets and a content type), so path traversal through container metadata
//!   is not possible; what is possible is a *declared size* bomb, and that must return `Err`
//!   without allocating what the file asks for.
//!
//! Cross-reference: `fuzz/` for the coverage-guided versions of these, and BENCHMARKS.md
//! 2026-10-18 (2) for the memory numbers behind the bomb defence.

use implode_core::format::{Header, CHUNK_ENTRY_LEN, FIXED_HEADER_LEN};
use implode_core::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use implode_core::stream::{compress_stream_to_vec, decompress_stream, Control};
use implode_core::{Error, Mode};

fn pack(bytes: &[u8]) -> Vec<u8> {
    // Force a full header: these tests patch fields in the fixed header and chunk
    // table, which the compact `vx` container does not have.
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

/// Deterministic non-text bytes, so "arbitrary input" includes data no filter recognises.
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

/// gz, tar, tar.gz, bz2, xz, zip, 7z, and the compressed-to-tiny bombs: each must survive
/// compression byte for byte, and so must every corruption of them.
#[test]
fn archives_round_trip_as_opaque_bytes() {
    for (name, bytes) in archives() {
        round_trip(&bytes, &name);
        // Truncated at several points: a half-archive is still a byte string.
        for eighths in 1..8 {
            let n = bytes.len() * eighths / 8;
            round_trip(&bytes[..n], &format!("{name} truncated to {n}"));
            round_trip(&bytes[n..], &format!("{name} without its first {n}"));
        }
        // Bit flips: one in the magic, one in the middle, one at the end.
        for at in [0, bytes.len() / 2, bytes.len() - 1] {
            let mut bad = bytes.clone();
            bad[at] ^= 0x5A;
            round_trip(&bad, &format!("{name} with byte {at} flipped"));
        }
    }
}

/// The bombs specifically: a few hundred bytes of xz that expand to 5 MiB, and a zip that
/// declares 5 MiB of zeros. Compressing one must not expand it - the engine has no idea what
/// is inside, so the output stays the size of the archive, not of its contents.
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

/// No path or file name reaches the container: `.vdx` has no name field, so an input whose
/// *host* path is `../../../../etc/passwd` cannot smuggle that string into the archive it
/// produces, and a container can never name a file for the host to write.
///
/// The `name` option is a routing hint only. It can legitimately change the content-type byte
/// (a `.txt` name routes as text, an extensionless one is sniffed), which is why the assertion
/// is about the string and the payload, not about byte equality of the containers.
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
    // Whatever the routing hint did, the payload is the payload.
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

/// Every truncation of a valid container must be an error, never a panic and never a success
/// with short output.
#[test]
fn truncated_container_is_an_error_not_a_panic() {
    let data = noise(64 * 1024);
    let packed = pack(&data);
    assert!(
        packed.len() > FIXED_HEADER_LEN + CHUNK_ENTRY_LEN,
        "need a real container"
    );
    for n in 0..packed.len() {
        match unpack(&packed[..n]) {
            Ok(v) => panic!("a {n}-byte prefix decoded to {} bytes", v.len()),
            Err(_) => {}
        }
    }
    // A byte appended after a valid container is a length mismatch, not a silent success.
    let mut extra = packed.clone();
    extra.push(0);
    assert!(unpack(&extra).is_err(), "trailing garbage accepted");
}

/// A declared size is a claim by the attacker. The decoder must reject the claim without
/// reserving what it asks for: the header can say 87 TB, and a chunk entry can say 4 GiB for
/// a few hundred bytes of payload.
#[test]
fn declared_size_bombs_are_errors() {
    let data = noise(64 * 1024);
    let packed = pack(&data);
    let (header, _) = Header::from_bytes(&packed).unwrap();
    let n_chunks = header.chunks.len();
    // The chunk table sits after the fixed header and the TLV records; `tlv_len` is a field
    // of the fixed layout, so its offset comes from the format's own table rather than a
    // number copied into the test.
    let tlv_at = Header::FIXED_LAYOUT
        .iter()
        .find(|(n, _, _)| *n == "tlv_len")
        .unwrap()
        .1;
    let tlv_len = u32::from_le_bytes(packed[tlv_at..tlv_at + 4].try_into().unwrap()) as usize;
    let table_start = FIXED_HEADER_LEN + tlv_len;

    // 1. The file-level declared original size (offset 16 in the fixed header, u64 LE).
    let mut evil = packed.clone();
    evil[16..24].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(
        unpack(&evil).is_err(),
        "a 2^64-1 original size was accepted"
    );

    // 2. A chunk entry's original size (offset 8 within the entry, u32 LE).
    for i in 0..n_chunks {
        let mut evil = packed.clone();
        let at = table_start + i * CHUNK_ENTRY_LEN + 8;
        evil[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(
            unpack(&evil).is_err(),
            "chunk {i} claiming 4 GiB was accepted"
        );
    }

    // 3. A chunk entry's *compressed* size (offset 12), which is what slices the body: a
    //    larger claim must not read past the body, a smaller one must not decode.
    let last = table_start + (n_chunks - 1) * CHUNK_ENTRY_LEN + 12;
    let mut evil = packed.clone();
    evil[last..last + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(
        unpack(&evil).is_err(),
        "a chunk claiming the whole address space was accepted"
    );

    // 4. Small-but-wrong declared sizes are ordinary corruption: still an error, still no
    //    panic, on every chunk.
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

/// Empty and one-byte inputs, and arbitrary bytes across every mode: the format has to be
/// lossless on byte strings no filter or matcher was designed for.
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

// ---------------------------------------------------------------------------------------
// SEC through the streaming API: the path a host uses when it must not stage files.
// ---------------------------------------------------------------------------------------

/// Decode an untrusted container in memory, recompress what came back, and check both
/// sides. No temp files: the same three calls work on a pipe or inside a service, and the
/// decoder still verifies the container checksum by default.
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

        // Recompress the decoded bytes and decode again: the round trip is stable in memory.
        let (second, _) =
            compress_stream_to_vec(&back, &opts, &mut Control::new()).expect("recompress");
        let mut again = Vec::new();
        decompress_stream(&second[..], &mut again, &mut Control::new())
            .expect("decode recompressed");
        assert_eq!(
            again, bytes,
            "{name}: recompressed round trip changed the bytes"
        );

        // Every truncation of the streamed container is an error, never a panic or a short
        // "success": the stream path must be as strict as the buffer path.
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

/// The streaming decoder refuses a declared-size bomb *before* allocating or writing, with
/// the default limits and with an explicit absolute cap. Defaults are 1,000,000x expansion
/// and no absolute byte cap; the caller can lower either.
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
    let size_at = table_start + 8; // original_size within the single chunk entry

    // A chunk claiming 4 GiB from a 64 KiB container is 65 000x: over the 4096x default.
    // Both the file-level original size (offset 16) and the chunk size have to agree, or the
    // table-vs-header check rejects the container before the limit is consulted; a coherent
    // 4 GiB claim is the case the limit exists for.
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

    // The same container with an explicit 1 MiB cap: the claim is only 4 GiB, still refused,
    // and a *valid* 64 KiB container is refused too when the cap is below its real size.
    let mut ctl = Control::new();
    ctl.max_output_bytes = 1 << 20;
    let err = decompress_stream(&evil[..], &mut sink, &mut ctl).unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");
    let mut ctl = Control::new();
    ctl.max_output_bytes = 1024;
    let err = decompress_stream(&packed[..], &mut sink, &mut ctl).unwrap_err();
    assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");

    // A legitimately high-ratio file (8 MiB of zeros) stays under the default ratio and must
    // decode: the limits are a bomb guard, not a ban on compressible data.
    let zeros = vec![0u8; 8 << 20];
    let packed_zeros = pack(&zeros);
    let mut out = Vec::new();
    decompress_stream(&packed_zeros[..], &mut out, &mut Control::new())
        .expect("a legitimate high-ratio container was refused");
    assert_eq!(out.len(), zeros.len());
}
