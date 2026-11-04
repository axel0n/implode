use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::Command;

use sec::codec::{Decoder, Encoder, StreamCodec};
use sec::{inspect_archive, recompress, RecompressOptions};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn payload() -> Vec<u8> {
    let mut data = Vec::new();
    for _ in 0..20_000 {
        data.extend_from_slice(b"short echo compression ");
        data.extend_from_slice(&(0u8..=255).collect::<Vec<_>>());
    }
    data.extend((0..200_000u32).map(|i| (i.wrapping_mul(7919) % 256) as u8));
    data
}

fn compress(codec: StreamCodec, data: &[u8], level: Option<i32>) -> Vec<u8> {
    let level = codec.normalize_level(level).unwrap();
    let mut encoder = Encoder::new(codec, Vec::new(), level).unwrap();
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

fn decompress(codec: StreamCodec, data: &[u8]) -> Vec<u8> {
    let mut decoder = Decoder::new(codec, data).unwrap();
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).unwrap();
    out
}

fn options(codec: &str) -> RecompressOptions {
    RecompressOptions {
        codec: codec.into(),
        chunk_kb: 64,
        pool_mb: 1.0,
        verify: true,
        ..Default::default()
    }
}

#[test]
fn stream_gzip_to_zstd_roundtrip() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("payload.tar.gz");
    let dst = dir.path().join("payload.tar.zst");
    fs::write(&src, compress(StreamCodec::Gzip, &data, Some(1))).unwrap();

    let mut opts = options("zstd");
    opts.level = Some(3);
    let stats = recompress(&src, &dst, &opts).unwrap();

    assert_eq!(stats.mode, "stream");
    assert_eq!(stats.input_codec, "gzip");
    assert_eq!(stats.output_codec, "zstd");
    assert_eq!(stats.payload_bytes, data.len() as u64);
    assert_eq!(stats.verified, Some(true));
    assert_eq!(
        decompress(StreamCodec::Zstd, &fs::read(&dst).unwrap()),
        data
    );
}

#[test]
fn every_stream_codec_roundtrips() {
    let dir = TempDir::new().unwrap();
    let full = payload();
    let data = &full[..512 * 1024];
    for (index, codec) in [
        StreamCodec::Gzip,
        StreamCodec::Bzip2,
        StreamCodec::Xz,
        StreamCodec::Lzma,
        StreamCodec::Zstd,
        StreamCodec::Brotli,
    ]
    .into_iter()
    .enumerate()
    {
        let suffix = match codec {
            StreamCodec::Gzip => ".gz",
            StreamCodec::Bzip2 => ".bz2",
            StreamCodec::Xz => ".xz",
            StreamCodec::Lzma => ".lzma",
            StreamCodec::Zstd => ".zst",
            StreamCodec::Brotli => ".br",
            StreamCodec::Store => ".tar",
        };
        let src = dir.path().join(format!("in-{index}{suffix}"));
        let dst = dir.path().join(format!("out-{index}.xz"));
        fs::write(&src, compress(codec, data, None)).unwrap();
        let stats = recompress(&src, &dst, &options("xz")).unwrap();
        assert_eq!(
            decompress(StreamCodec::Xz, &fs::read(&dst).unwrap()),
            data,
            "codec {codec:?} failed"
        );
        assert_eq!(stats.verified, Some(true));
    }
}

#[test]
fn store_tar_to_gzip() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("plain.tar");
    let dst = dir.path().join("plain.tar.gz");
    fs::write(&src, &data).unwrap();
    let stats = recompress(&src, &dst, &options("auto")).unwrap();
    assert_eq!(stats.input_codec, "store");
    assert_eq!(
        decompress(StreamCodec::Gzip, &fs::read(&dst).unwrap()),
        data
    );
}

#[test]
fn detection_uses_magic_not_extension() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("mystery.bin");
    let dst = dir.path().join("out.tar.zst");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();
    let stats = recompress(&src, &dst, &options("auto")).unwrap();
    assert_eq!(stats.input_codec, "gzip");
    assert_eq!(
        decompress(StreamCodec::Zstd, &fs::read(&dst).unwrap()),
        data
    );
}

#[test]
fn dry_run_writes_nothing() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("payload.tar.gz");
    let dst = dir.path().join("never.tar.zst");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();

    let mut opts = options("zstd");
    opts.dry_run = true;
    let stats = recompress(&src, &dst, &opts).unwrap();
    assert!(!dst.exists());
    assert!(stats.output_bytes > 0);
    assert_eq!(stats.actual_disk_write_bytes(), 0);
}

#[test]
fn only_the_final_output_is_created() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("payload.tar.gz");
    let dst = dir.path().join("payload.tar.zst");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();

    recompress(&src, &dst, &options("zstd")).unwrap();
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 2, "unexpected files: {names:?}");
}

#[test]
fn same_input_and_output_is_rejected() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("a.tar.gz");
    fs::write(&src, compress(StreamCodec::Gzip, b"hello", None)).unwrap();
    let mut opts = options("auto");
    opts.force = true;
    assert!(recompress(&src, &src, &opts).is_err());
}

#[test]
fn existing_output_requires_force() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("a.tar.gz");
    let dst = dir.path().join("b.tar.zst");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();
    fs::write(&dst, b"keep me").unwrap();

    assert!(recompress(&src, &dst, &options("auto")).is_err());
    let mut opts = options("auto");
    opts.force = true;
    recompress(&src, &dst, &opts).unwrap();
}

fn make_zip(path: &Path, data: &[u8]) {
    let file = fs::File::create(path).unwrap();
    let mut writer = ZipWriter::new(file);
    writer.set_comment("archive comment").unwrap();

    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .unix_permissions(0o100644);
    writer.start_file("a.txt", options).unwrap();
    writer.write_all(data).unwrap();

    writer.start_file("empty.txt", options).unwrap();

    writer.start_file("unicode-éè.txt", options).unwrap();
    writer.write_all("café ☃".as_bytes()).unwrap();

    writer
        .add_directory("dir/", SimpleFileOptions::default())
        .unwrap();
    writer.finish().unwrap();
}

#[test]
fn zip_to_zstd_roundtrip_and_metadata() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("app.zip");
    let dst = dir.path().join("app-small.zip");
    make_zip(&src, &data);

    let mut opts = options("zstd");
    opts.level = Some(19);
    let stats = recompress(&src, &dst, &opts).unwrap();

    assert_eq!(stats.mode, "zip");
    assert_eq!(stats.entries, 4);
    assert_eq!(stats.verified, Some(true));

    let mut source = ZipArchive::new(fs::File::open(&src).unwrap()).unwrap();
    let mut output = ZipArchive::new(fs::File::open(&dst).unwrap()).unwrap();
    assert_eq!(source.comment(), output.comment());
    assert_eq!(source.len(), output.len());

    for index in 0..source.len() {
        let mut a = source.by_index(index).unwrap();
        let mut b = output.by_index(index).unwrap();
        assert_eq!(a.name().unwrap(), b.name().unwrap());
        if a.is_dir() {
            assert_eq!(b.compression(), CompressionMethod::Stored);
            continue;
        }
        assert_eq!(b.compression(), CompressionMethod::Zstd);
        let mut a_data = Vec::new();
        let mut b_data = Vec::new();
        a.read_to_end(&mut a_data).unwrap();
        b.read_to_end(&mut b_data).unwrap();
        assert_eq!(a_data, b_data);
    }
}

#[test]
fn zip_keep_preserves_entry_methods() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("mixed.zip");
    {
        let file = fs::File::create(&src).unwrap();
        let mut writer = ZipWriter::new(file);
        for (name, method) in [
            ("stored.bin", CompressionMethod::Stored),
            ("deflated.txt", CompressionMethod::Deflated),
            ("bzip2.txt", CompressionMethod::Bzip2),
            ("xz.txt", CompressionMethod::Xz),
        ] {
            let options = SimpleFileOptions::default().compression_method(method);
            writer.start_file(name, options).unwrap();
            writer.write_all(b"short echo compression payload").unwrap();
        }
        writer.finish().unwrap();
    }

    let dst = dir.path().join("mixed-keep.zip");
    let stats = recompress(&src, &dst, &options("keep")).unwrap();
    assert_eq!(stats.verified, Some(true));

    let mut source = ZipArchive::new(fs::File::open(&src).unwrap()).unwrap();
    let mut output = ZipArchive::new(fs::File::open(&dst).unwrap()).unwrap();
    for index in 0..source.len() {
        let a = source.by_index(index).unwrap();
        let b = output.by_index(index).unwrap();
        assert_eq!(a.compression(), b.compression());
    }
}

#[test]
fn zip_dry_run_creates_nothing() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("app.zip");
    let dst = dir.path().join("never.zip");
    make_zip(&src, &payload());
    let mut opts = options("deflate");
    opts.dry_run = true;
    let stats = recompress(&src, &dst, &opts).unwrap();
    assert!(!dst.exists());
    assert!(stats.output_bytes > 0);
}

#[test]
fn zip_rejects_stream_codec() {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("app.zip");
    make_zip(&src, &payload());
    assert!(recompress(&src, dir.path().join("out.zip"), &options("gzip")).is_err());
}

#[test]
fn inspect_stream_deep() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("a.tar.gz");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();
    let shallow = inspect_archive(&src, false).unwrap();
    assert!(shallow["uncompressed_bytes"].is_null());
    let deep = inspect_archive(&src, true).unwrap();
    assert_eq!(
        deep["uncompressed_bytes"].as_u64().unwrap(),
        data.len() as u64
    );
}

#[test]
fn cli_json_recompress() {
    let dir = TempDir::new().unwrap();
    let data = payload();
    let src = dir.path().join("a.tar.gz");
    let dst = dir.path().join("b.tar.xz");
    fs::write(&src, compress(StreamCodec::Gzip, &data, None)).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_sec"))
        .args([
            "recompress",
            src.to_str().unwrap(),
            "-o",
            dst.to_str().unwrap(),
            "--json",
            "--verify",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["output_codec"], "xz");
    assert_eq!(json["verified"], true);
    assert_eq!(decompress(StreamCodec::Xz, &fs::read(&dst).unwrap()), data);
}
