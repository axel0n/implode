//! ZIP entry-by-entry streaming recompression.
//!
//! The source and destination are both open at the same time.  Each entry is
//! decompressed into the shared RAM pool, recompressed, and appended to the new
//! archive.  No extracted file is ever created.

use std::fs::File;
use std::io::{self, BufReader};
use std::path::Path;
use std::sync::Arc;

use zip::write::FullFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::codec::ZSTD_LEVEL_MAX;
use crate::error::{SecError, SecResult};
use crate::pipeline::pump;
use crate::pool::BufferPool;
use crate::progress::Progress;
use crate::sink::OutputSink;
use crate::stats::RunStats;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZipCodec {
    Keep,
    Store,
    Deflate,
    Bzip2,
    Xz,
    Zstd,
}

impl ZipCodec {
    pub fn parse(name: &str) -> SecResult<Self> {
        match name {
            "auto" | "keep" => Ok(Self::Keep),
            "store" | "none" => Ok(Self::Store),
            "deflate" | "zip" => Ok(Self::Deflate),
            "bzip2" | "bz2" => Ok(Self::Bzip2),
            // The Rust ZIP writer supports XZ encoding but not legacy LZMA
            // encoding; both names select XZ for output.
            "lzma" | "xz" => Ok(Self::Xz),
            "zstd" | "zst" => Ok(Self::Zstd),
            other => Err(SecError::UnsupportedCodec(format!(
                "unknown ZIP codec: {other:?}; choose keep, store, deflate, bzip2, xz or zstd"
            ))),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::Store => "store",
            Self::Deflate => "deflate",
            Self::Bzip2 => "bzip2",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
        }
    }

    pub fn is_keep(self) -> bool {
        self == Self::Keep
    }
}

fn method_name(method: CompressionMethod) -> &'static str {
    match method {
        CompressionMethod::Stored => "store",
        CompressionMethod::Deflated => "deflate",
        CompressionMethod::Bzip2 => "bzip2",
        CompressionMethod::Lzma => "lzma",
        CompressionMethod::Xz => "xz",
        CompressionMethod::Zstd => "zstd",
        _ => "unsupported",
    }
}

fn target_method(codec: ZipCodec, source: CompressionMethod) -> SecResult<CompressionMethod> {
    if codec.is_keep() {
        return match source {
            CompressionMethod::Stored
            | CompressionMethod::Deflated
            | CompressionMethod::Bzip2
            | CompressionMethod::Xz
            | CompressionMethod::Zstd => Ok(source),
            // The Rust zip writer can decode LZMA but cannot encode it.
            // XZ is the closest supported method and keeps the data lossless.
            CompressionMethod::Lzma => Ok(CompressionMethod::Xz),
            _ => Err(SecError::UnsupportedFormat(format!(
                "ZIP entry uses unsupported compression method {source:?}; \
                 recompress it with another tool first"
            ))),
        };
    }
    Ok(match codec {
        ZipCodec::Store => CompressionMethod::Stored,
        ZipCodec::Deflate => CompressionMethod::Deflated,
        ZipCodec::Bzip2 => CompressionMethod::Bzip2,
        ZipCodec::Xz => CompressionMethod::Xz,
        ZipCodec::Zstd => CompressionMethod::Zstd,
        ZipCodec::Keep => unreachable!(),
    })
}

fn method_level(method: CompressionMethod, explicit: Option<i32>) -> SecResult<Option<i64>> {
    let (lo, hi, default) = match method {
        CompressionMethod::Stored => return Ok(None),
        CompressionMethod::Deflated => (0, 9, 9),
        CompressionMethod::Bzip2 => (1, 9, 9),
        CompressionMethod::Lzma | CompressionMethod::Xz => (0, 9, 6),
        CompressionMethod::Zstd => (1, ZSTD_LEVEL_MAX, 12),
        _ => {
            return Err(SecError::UnsupportedCodec(format!(
                "ZIP entry uses unsupported compression method {method:?}"
            )))
        }
    };
    let level = explicit.unwrap_or(default);
    if !(lo..=hi).contains(&level) {
        return Err(SecError::UnsupportedCodec(format!(
            "{} level must be between {lo} and {hi} (got {level})",
            method_name(method)
        )));
    }
    Ok(Some(level as i64))
}

/// Split a raw extra-data blob into (header id, payload) pairs.
fn parse_extra_fields(mut extra: &[u8]) -> Vec<(u16, Vec<u8>)> {
    let mut fields = Vec::new();
    while extra.len() >= 4 {
        let id = u16::from_le_bytes([extra[0], extra[1]]);
        let len = u16::from_le_bytes([extra[2], extra[3]]) as usize;
        if extra.len() < 4 + len {
            break;
        }
        let data = extra[4..4 + len].to_vec();
        extra = &extra[4 + len..];
        // ZIP64 sizes and AES parameters no longer apply after a rewrite.
        if id != 0x0001 && id != 0x9901 {
            fields.push((id, data));
        }
    }
    fields
}

fn entry_options(
    source: &zip::read::ZipFile<'_, BufReader<File>>,
    method: CompressionMethod,
    level: Option<i64>,
    extra: &[(u16, Vec<u8>)],
) -> FullFileOptions<'static, 'static> {
    let comment = source.comment().to_string();
    let mut options: FullFileOptions<'static, 'static> = source
        .options()
        .compression_method(method)
        .compression_level(level)
        .into_full_options();

    if !comment.is_empty() {
        options = options.with_file_comment(comment);
    }
    for (id, data) in extra {
        // Some fields are only valid in one header; ignore rejected ones.
        let _ = options.add_extra_field(*id, data, false);
    }
    options
}

#[allow(clippy::too_many_arguments)]
pub fn transcode_zip(
    src: &Path,
    dst: &Path,
    codec: ZipCodec,
    level: Option<i32>,
    pool: &Arc<BufferPool>,
    progress: Option<&Progress>,
    stats: &mut RunStats,
    dry_run: bool,
) -> SecResult<()> {
    // Validate the requested method before creating or truncating output.
    if !codec.is_keep() {
        let method = target_method(codec, CompressionMethod::Stored)?;
        method_level(method, level)?;
    }

    let file = File::open(src)?;
    let mut archive = ZipArchive::new(BufReader::with_capacity(1 << 20, file))?;
    let entry_count = archive.len();

    let total_payload: u64 = {
        let mut total = 0u64;
        for index in 0..entry_count {
            let entry = archive.by_index(index)?;
            if !entry.is_dir() {
                total = total.saturating_add(entry.size());
            }
        }
        total
    };
    if let Some(p) = progress {
        p.set_total(Some(total_payload));
    }

    let sink = if dry_run {
        OutputSink::counting()
    } else {
        OutputSink::file(File::create(dst)?)
    };
    let mut writer = ZipWriter::new(sink);
    writer.set_raw_comment(archive.comment().to_vec().into_boxed_slice())?;
    let mut remapped_lzma = false;

    for index in 0..entry_count {
        let mut reader = archive.by_index(index)?;
        let name = reader.name()?.into_owned();
        if let Some(p) = progress {
            p.set_label(format!(
                "[{}/{}] {}",
                index + 1,
                entry_count,
                &name[..name.len().min(40)]
            ));
        }

        let extra = reader
            .extra_data()
            .map(|raw| parse_extra_fields(&raw))
            .unwrap_or_default();

        if reader.is_dir() {
            let options = entry_options(&reader, CompressionMethod::Stored, None, &extra);
            writer.add_directory(name, options)?;
            stats.entries += 1;
            continue;
        }

        let source_method = reader.compression();
        let method = target_method(codec, source_method)?;
        if codec.is_keep() && source_method == CompressionMethod::Lzma {
            remapped_lzma = true;
        }
        let entry_level = method_level(method, level)?;
        let options = entry_options(&reader, method, entry_level, &extra);
        writer.start_file(name, options)?;

        let pump_stats = pump(&mut reader, &mut writer, pool, progress, true)?;
        stats.payload_bytes += pump_stats.payload_bytes;
        stats.chunks += pump_stats.chunks;
        stats.crc32 = Some(pump_stats.crc32);
        stats.entries += 1;
    }

    let sink = writer.finish()?;
    stats.output_bytes = sink.finish()?;
    stats.input_codec = "zip".into();
    stats.output_codec = codec.name().into();
    stats.level = level;
    if remapped_lzma {
        stats.note = "LZMA entries rewritten as XZ (the Rust zip writer cannot encode LZMA)".into();
    } else if codec.is_keep() && level.is_none() {
        stats.note = "entry methods kept; per-method default levels".into();
    }
    Ok(())
}

/// Read every entry back to force CRC verification.
pub fn verify_zip(path: &Path) -> SecResult<bool> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(BufReader::with_capacity(1 << 20, file))?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        io::copy(&mut entry, &mut io::sink())?;
    }
    Ok(true)
}

/// Metadata-only ZIP inspection.
pub fn inspect_zip(path: &Path) -> SecResult<serde_json::Value> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(BufReader::with_capacity(1 << 20, file))?;
    let mut entries = Vec::new();
    let mut total_raw = 0u64;
    let mut total_compressed = 0u64;

    for index in 0..archive.len() {
        let entry = archive.by_index(index)?;
        let size = entry.size();
        let compressed = entry.compressed_size();
        total_raw = total_raw.saturating_add(size);
        total_compressed = total_compressed.saturating_add(compressed);
        entries.push(serde_json::json!({
            "name": entry.name()?,
            "method": method_name(entry.compression()),
            "size": size,
            "compressed": compressed,
            "ratio": if size == 0 { 0.0 } else { compressed as f64 / size as f64 },
            "is_dir": entry.is_dir(),
            "encrypted": entry.encrypted(),
            "crc32": entry.crc32(),
            "unix_mode": entry.unix_mode(),
            "comment": entry.comment(),
        }));
    }

    Ok(serde_json::json!({
        "kind": "zip",
        "path": path.to_string_lossy(),
        "entry_count": entries.len(),
        "uncompressed_bytes": total_raw,
        "compressed_bytes": total_compressed,
        "comment": String::from_utf8_lossy(archive.comment()),
        "entries": entries,
    }))
}
