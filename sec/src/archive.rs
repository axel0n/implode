//! Format dispatch and the public [`recompress`] API.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use serde::Serialize;

use crate::codec::Decoder;
use crate::codec::StreamCodec;
use crate::error::{SecError, SecResult};
use crate::pool::BufferPool;
use crate::progress::Progress;
use crate::stats::RunStats;
use crate::streams::{transcode_stream, verify_stream};
use crate::zipx::{inspect_zip, transcode_zip, verify_zip, ZipCodec};

#[derive(Debug, Clone)]
pub struct RecompressOptions {
    pub codec: String,
    pub level: Option<i32>,
    pub pool_mb: f64,
    pub chunk_kb: usize,
    pub dry_run: bool,
    pub verify: bool,
    pub force: bool,
    pub progress: bool,
}

impl Default for RecompressOptions {
    fn default() -> Self {
        Self {
            codec: "auto".into(),
            level: None,
            pool_mb: 64.0,
            chunk_kb: 1024,
            dry_run: false,
            verify: false,
            force: false,
            progress: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum InputFormat {
    Zip,
    Stream(StreamCodec),
}

fn detect_input(path: &Path) -> SecResult<InputFormat> {
    let mut file = fs::File::open(path)?;
    let mut head = [0u8; 8];
    let n = file.read(&mut head)?;
    let head = &head[..n];

    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
    {
        return Ok(InputFormat::Zip);
    }
    if let Some(codec) = StreamCodec::from_magic(head) {
        return Ok(InputFormat::Stream(codec));
    }
    if let Some(codec) = StreamCodec::from_extension(path) {
        return Ok(InputFormat::Stream(codec));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".zip") || lower.ends_with(".zipx") {
        return Ok(InputFormat::Zip);
    }
    Err(SecError::UnsupportedFormat(format!(
        "cannot tell what kind of archive {} is; use a known extension \
         (.zip, .tar.gz, .zst, ...)",
        path.display()
    )))
}

/// Open the decoded payload of a stream archive (gzip, bzip2, xz, zstd,
/// brotli, or a plain tar) without writing an intermediate file.
///
/// ZIPs need entry-by-entry handling and are rejected here; use
/// [`inspect_archive`] or the ZIP APIs for those.
pub fn open_decoded_stream(path: impl AsRef<Path>) -> SecResult<Box<dyn Read>> {
    let path = path.as_ref();
    match detect_input(path)? {
        InputFormat::Zip => Err(SecError::UnsupportedFormat(
            "ZIP archives need entry-by-entry import; open_decoded_stream is stream-only".into(),
        )),
        InputFormat::Stream(codec) => {
            let file = fs::File::open(path)?;
            Ok(Box::new(Decoder::new(
                codec,
                std::io::BufReader::with_capacity(1 << 20, file),
            )?))
        }
    }
}

fn resolve_stream_output(
    dst: &Path,
    requested: &str,
    input_codec: StreamCodec,
) -> SecResult<StreamCodec> {
    if requested.eq_ignore_ascii_case("auto") {
        let lower = dst.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".zip") || lower.ends_with(".zipx") {
            return Err(SecError::UnsupportedFormat(
                "cannot turn a single stream into a ZIP archive".into(),
            ));
        }
        return StreamCodec::from_extension(dst).ok_or_else(|| {
            SecError::UnsupportedFormat(format!(
                "cannot infer an output codec from {}; use --codec \
                 (gzip, bzip2, xz, lzma, zstd, brotli, store)",
                dst.display()
            ))
        });
    }
    if requested.eq_ignore_ascii_case("keep") {
        return Ok(input_codec);
    }
    if requested.eq_ignore_ascii_case("deflate") || requested.eq_ignore_ascii_case("zip") {
        return Err(SecError::UnsupportedCodec(
            "deflate is a ZIP entry method; use gzip for streams".into(),
        ));
    }
    StreamCodec::parse(requested)
}

fn resolve_zip_output(dst: &Path, requested: &str) -> SecResult<ZipCodec> {
    if requested.eq_ignore_ascii_case("auto") || requested.eq_ignore_ascii_case("keep") {
        if let Some(codec) = StreamCodec::from_extension(dst) {
            return Err(SecError::UnsupportedFormat(format!(
                "a ZIP input produces a ZIP output; choose a .zip name or an \
                 explicit ZIP codec such as --codec zstd (the {} name would \
                 suggest a stream container)",
                codec.name()
            )));
        }
        return Ok(ZipCodec::Keep);
    }
    ZipCodec::parse(requested)
}

fn same_file(a: &Path, b: &Path) -> bool {
    if !b.exists() {
        return false;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn check_paths(src: &Path, dst: &Path, force: bool) -> SecResult<()> {
    if !src.exists() {
        return Err(SecError::message(format!(
            "input does not exist: {}",
            src.display()
        )));
    }
    if !src.is_file() {
        return Err(SecError::message(format!(
            "input is not a regular file: {}",
            src.display()
        )));
    }
    if dst.is_dir() {
        return Err(SecError::message(format!(
            "output is a directory: {}",
            dst.display()
        )));
    }
    if same_file(src, dst) {
        return Err(SecError::message(
            "input and output are the same file; choose a new output",
        ));
    }
    if dst.exists() && !force {
        return Err(SecError::message(format!(
            "output already exists (use --force to overwrite): {}",
            dst.display()
        )));
    }
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

/// Recompress `src` into `dst` without ever writing the payload to disk.
pub fn recompress(
    src: impl AsRef<Path>,
    dst: impl AsRef<Path>,
    options: &RecompressOptions,
) -> SecResult<RunStats> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    check_paths(src, dst, options.force)?;

    let format = detect_input(src)?;
    let input_bytes = fs::metadata(src)?.len();
    let level = options.level;

    let (mode, input_codec, output_codec, zip_codec, stream_out, stream_level) = match format {
        InputFormat::Zip => {
            let codec = resolve_zip_output(dst, &options.codec)?;
            (
                "zip",
                "zip".to_string(),
                codec.name().to_string(),
                Some(codec),
                None,
                None,
            )
        }
        InputFormat::Stream(input_codec) => {
            let output = resolve_stream_output(dst, &options.codec, input_codec)?;
            let level = output.normalize_level(level)?;
            (
                "stream",
                input_codec.name().to_string(),
                output.name().to_string(),
                None,
                Some(output),
                Some(level),
            )
        }
    };

    if let Some(codec) = zip_codec {
        if !codec.is_keep() {
            // Validate the requested level before touching the output.
            // The actual per-method validation happens in zipx.
            if let Some(level) = level {
                if !(0..=22).contains(&level) {
                    return Err(SecError::UnsupportedCodec(format!(
                        "ZIP level must be between 0 and 22 (got {level})"
                    )));
                }
            }
        }
    }

    let chunk_size = options.chunk_kb.max(1) * 1024;
    let capacity = ((options.pool_mb.max(0.01)) * 1024.0 * 1024.0) as u64;
    let pool = BufferPool::new(chunk_size, capacity);
    let total_hint = None;
    let progress = Progress::new(options.progress && !options.dry_run, total_hint, "");

    let mut stats = RunStats {
        mode: mode.into(),
        input_path: src.to_string_lossy().into_owned(),
        output_path: if options.dry_run {
            "<dry-run>".into()
        } else {
            dst.to_string_lossy().into_owned()
        },
        input_codec: input_codec.clone(),
        output_codec: output_codec.clone(),
        level: level.or(stream_level),
        input_bytes,
        dry_run: options.dry_run,
        pool_capacity_bytes: pool.capacity_bytes(),
        buffer_size: pool.buffer_size(),
        max_buffers: pool.max_buffers(),
        ..Default::default()
    };

    let started = Instant::now();
    let result = match format {
        InputFormat::Zip => transcode_zip(
            src,
            dst,
            zip_codec.unwrap(),
            level,
            &pool,
            Some(&progress),
            &mut stats,
            options.dry_run,
        ),
        InputFormat::Stream(input_codec) => transcode_stream(
            src,
            dst,
            input_codec,
            stream_out.unwrap(),
            stream_level.unwrap(),
            &pool,
            Some(&progress),
            &mut stats,
            options.dry_run,
        ),
    };

    stats.duration_s = started.elapsed().as_secs_f64();
    stats.pool_peak_bytes = pool.peak_bytes();
    stats.peak_in_use_buffers = pool.peak_in_use_buffers();
    progress.finish();

    if let Err(err) = result {
        if !options.dry_run {
            let _ = fs::remove_file(dst);
        }
        return Err(err);
    }

    if options.verify && !options.dry_run {
        let ok = match format {
            InputFormat::Zip => verify_zip(dst)?,
            InputFormat::Stream(_) => {
                verify_stream(dst, stream_out.unwrap(), stats.crc32, stats.payload_bytes)?
            }
        };
        stats.verified = Some(ok);
        if !ok {
            let _ = fs::remove_file(dst);
            return Err(SecError::Integrity(format!(
                "verification failed for {}; the output was removed",
                dst.display()
            )));
        }
    }

    Ok(stats)
}

#[derive(Debug, Serialize)]
struct StreamInspect {
    kind: &'static str,
    path: String,
    codec: String,
    compressed_bytes: u64,
    uncompressed_bytes: Option<u64>,
    crc32: Option<u32>,
}

/// Describe an archive.  `deep` decompresses streams once to get exact size
/// and CRC, without writing anything.
pub fn inspect_archive(path: impl AsRef<Path>, deep: bool) -> SecResult<serde_json::Value> {
    let path = path.as_ref();
    if !path.is_file() {
        return Err(SecError::message(format!(
            "input does not exist: {}",
            path.display()
        )));
    }
    let format = detect_input(path)?;
    let size = fs::metadata(path)?.len();

    match format {
        InputFormat::Zip => inspect_zip(path),
        InputFormat::Stream(codec) => {
            let mut result = StreamInspect {
                kind: "stream",
                path: path.to_string_lossy().into_owned(),
                codec: codec.name().into(),
                compressed_bytes: size,
                uncompressed_bytes: None,
                crc32: None,
            };
            if deep {
                let file = fs::File::open(path)?;
                let mut decoder =
                    Decoder::new(codec, std::io::BufReader::with_capacity(1 << 20, file))?;
                let mut hasher = crc32fast::Hasher::new();
                let mut raw = 0u64;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    let n = decoder.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    raw += n as u64;
                    hasher.update(&buf[..n]);
                }
                result.uncompressed_bytes = Some(raw);
                result.crc32 = Some(hasher.finalize());
            }
            Ok(serde_json::to_value(result).unwrap_or_default())
        }
    }
}

/// Convenience wrapper for callers that only have a path and no options.
pub fn recompress_default(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> SecResult<RunStats> {
    recompress(src, dst, &RecompressOptions::default())
}
