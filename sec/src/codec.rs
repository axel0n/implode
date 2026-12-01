//! Streaming codec registry.
//!
//! Readers and writers wrap an already-open stream.  No factory here ever
//! touches a path, so no codec can secretly create a temporary file.

use std::io::{self, Read, Write};
use std::path::Path;

use brotli::{CompressorWriter, Decompressor};
use bzip2::read::MultiBzDecoder;
use bzip2::write::BzEncoder;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use lzma_rust2::{LzmaOptions, LzmaReader, LzmaWriter, XzOptions, XzReader, XzWriter};
use zstd::stream::read::Decoder as ZstdDecoder;
use zstd::stream::write::Encoder as ZstdEncoder;

use crate::error::{SecError, SecResult};

pub const BROTLI_LEVEL_MAX: u32 = 11;
pub const ZSTD_LEVEL_MAX: i32 = 22;
/// Decoder dictionary/model budget for LZMA and XZ, in KiB. The shared buffer pool
/// bounds streaming memory; this bounds what the codec itself may allocate from a
/// header field in an untrusted archive. 256 MiB admits the usual `xz -9e` dictionary
/// (64 MiB) plus decoder overhead while rejecting a multi-gigabyte header claim.
pub const DECODER_MEM_LIMIT_KB: u32 = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamCodec {
    Store,
    Gzip,
    Bzip2,
    Xz,
    Lzma,
    Zstd,
    Brotli,
}

impl StreamCodec {
    pub fn name(self) -> &'static str {
        match self {
            Self::Store => "store",
            Self::Gzip => "gzip",
            Self::Bzip2 => "bzip2",
            Self::Xz => "xz",
            Self::Lzma => "lzma",
            Self::Zstd => "zstd",
            Self::Brotli => "brotli",
        }
    }

    pub fn parse(name: &str) -> SecResult<Self> {
        match name {
            "store" | "none" | "tar" => Ok(Self::Store),
            "gzip" | "gz" => Ok(Self::Gzip),
            "bzip2" | "bz2" => Ok(Self::Bzip2),
            "xz" => Ok(Self::Xz),
            "lzma" => Ok(Self::Lzma),
            "zstd" | "zst" => Ok(Self::Zstd),
            "brotli" | "br" => Ok(Self::Brotli),
            other => Err(SecError::UnsupportedCodec(format!(
                "unknown stream codec: {other:?}"
            ))),
        }
    }

    pub fn from_extension(path: impl AsRef<Path>) -> Option<Self> {
        let name = path.as_ref().to_string_lossy().to_ascii_lowercase();
        // Check the longest/most specific suffixes first.
        for (suffix, codec) in [
            (".tar", Self::Store),
            (".gzip", Self::Gzip),
            (".tgz", Self::Gzip),
            (".gz", Self::Gzip),
            (".tbz2", Self::Bzip2),
            (".tbz", Self::Bzip2),
            (".bz2", Self::Bzip2),
            (".txz", Self::Xz),
            (".xz", Self::Xz),
            (".lzma", Self::Lzma),
            (".zstd", Self::Zstd),
            (".zst", Self::Zstd),
            (".brotli", Self::Brotli),
            (".br", Self::Brotli),
        ] {
            if name.ends_with(suffix) {
                return Some(codec);
            }
        }
        None
    }

    pub fn from_magic(head: &[u8]) -> Option<Self> {
        if head.starts_with(&[0x1f, 0x8b]) {
            Some(Self::Gzip)
        } else if head.starts_with(b"BZh") {
            Some(Self::Bzip2)
        } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0x00]) {
            Some(Self::Xz)
        } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            Some(Self::Zstd)
        } else {
            None
        }
    }

    pub fn default_level(self) -> i32 {
        match self {
            Self::Store => 0,
            Self::Gzip => 9,
            Self::Bzip2 => 9,
            Self::Xz | Self::Lzma => 6,
            Self::Zstd => 12,
            Self::Brotli => 9,
        }
    }

    pub fn level_range(self) -> Option<(i32, i32)> {
        match self {
            Self::Store => None,
            Self::Gzip => Some((0, 9)),
            Self::Bzip2 => Some((1, 9)),
            Self::Xz | Self::Lzma => Some((0, 9)),
            Self::Zstd => Some((1, ZSTD_LEVEL_MAX)),
            Self::Brotli => Some((0, BROTLI_LEVEL_MAX as i32)),
        }
    }

    pub fn normalize_level(self, level: Option<i32>) -> SecResult<i32> {
        match self.level_range() {
            None => {
                if level.is_some_and(|l| l != 0) {
                    return Err(SecError::UnsupportedCodec(
                        "the 'store' codec does not accept a level".into(),
                    ));
                }
                Ok(0)
            }
            Some((lo, hi)) => {
                let level = level.unwrap_or_else(|| self.default_level());
                if !(lo..=hi).contains(&level) {
                    return Err(SecError::UnsupportedCodec(format!(
                        "{} level must be between {lo} and {hi} (got {level})",
                        self.name()
                    )));
                }
                Ok(level)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Encoder
// ---------------------------------------------------------------------------

pub enum Encoder<W: Write> {
    Store(W),
    Gzip(GzEncoder<W>),
    Bzip2(BzEncoder<W>),
    Xz(Box<XzWriter<W>>),
    Lzma(Box<LzmaWriter<W>>),
    Zstd(Box<ZstdEncoder<'static, W>>),
    Brotli(Box<CompressorWriter<W>>),
}

impl<W: Write> Encoder<W> {
    pub fn new(codec: StreamCodec, writer: W, level: i32) -> SecResult<Self> {
        let level = codec.normalize_level(Some(level))?;
        let enc = match codec {
            StreamCodec::Store => Self::Store(writer),
            StreamCodec::Gzip => Self::Gzip(GzEncoder::new(
                writer,
                flate2::Compression::new(level as u32),
            )),
            StreamCodec::Bzip2 => Self::Bzip2(BzEncoder::new(
                writer,
                bzip2::Compression::new(level as u32),
            )),
            StreamCodec::Xz => Self::Xz(Box::new(
                XzWriter::new(writer, XzOptions::with_preset(level as u32))
                    .map_err(SecError::Io)?,
            )),
            StreamCodec::Lzma => {
                let options = LzmaOptions::with_preset(level as u32);
                Self::Lzma(Box::new(
                    LzmaWriter::new_use_header(writer, &options, None).map_err(SecError::Io)?,
                ))
            }
            StreamCodec::Zstd => Self::Zstd(Box::new(
                ZstdEncoder::new(writer, level).map_err(SecError::Io)?,
            )),
            StreamCodec::Brotli => Self::Brotli(Box::new(CompressorWriter::new(
                writer,
                64 * 1024,
                level as u32,
                22,
            ))),
        };
        Ok(enc)
    }

    /// Finish the compressed stream, returning the underlying writer.
    pub fn finish(self) -> SecResult<W> {
        let writer = match self {
            Self::Store(w) => w,
            Self::Gzip(w) => w.finish().map_err(SecError::Io)?,
            Self::Bzip2(w) => w.finish().map_err(SecError::Io)?,
            Self::Xz(w) => w.finish().map_err(SecError::Io)?,
            Self::Lzma(w) => w.finish().map_err(SecError::Io)?,
            Self::Zstd(w) => w.finish().map_err(SecError::Io)?,
            Self::Brotli(mut w) => {
                w.flush().map_err(SecError::Io)?;
                w.into_inner()
            }
        };
        Ok(writer)
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Store(w) => w.write(buf),
            Self::Gzip(w) => w.write(buf),
            Self::Bzip2(w) => w.write(buf),
            Self::Xz(w) => w.write(buf),
            Self::Lzma(w) => w.write(buf),
            Self::Zstd(w) => w.write(buf),
            Self::Brotli(w) => w.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Store(w) => w.flush(),
            Self::Gzip(w) => w.flush(),
            Self::Bzip2(w) => w.flush(),
            Self::Xz(w) => w.flush(),
            Self::Lzma(w) => w.flush(),
            Self::Zstd(w) => w.flush(),
            Self::Brotli(w) => w.flush(),
        }
    }
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

pub enum Decoder<R: Read> {
    Store(R),
    Gzip(Box<MultiGzDecoder<R>>),
    Bzip2(Box<MultiBzDecoder<R>>),
    Xz(Box<XzReader<R>>),
    Lzma(Box<LzmaReader<R>>),
    Zstd(Box<ZstdDecoder<'static, io::BufReader<R>>>),
    Brotli(Box<Decompressor<R>>),
}

impl<R: Read> Decoder<R> {
    pub fn new(codec: StreamCodec, reader: R) -> SecResult<Self> {
        let dec = match codec {
            StreamCodec::Store => Self::Store(reader),
            StreamCodec::Gzip => Self::Gzip(Box::new(MultiGzDecoder::new(reader))),
            StreamCodec::Bzip2 => Self::Bzip2(Box::new(MultiBzDecoder::new(reader))),
            StreamCodec::Xz => Self::Xz(Box::new(XzReader::new_mem_limit(
                reader,
                true,
                DECODER_MEM_LIMIT_KB,
            ))),
            StreamCodec::Lzma => Self::Lzma(Box::new(
                LzmaReader::new_mem_limit(reader, DECODER_MEM_LIMIT_KB, None)
                    .map_err(SecError::Io)?,
            )),
            StreamCodec::Zstd => {
                Self::Zstd(Box::new(ZstdDecoder::new(reader).map_err(SecError::Io)?))
            }
            StreamCodec::Brotli => Self::Brotli(Box::new(Decompressor::new(reader, 64 * 1024))),
        };
        Ok(dec)
    }
}

impl<R: Read> Read for Decoder<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Store(r) => r.read(buf),
            Self::Gzip(r) => r.read(buf),
            Self::Bzip2(r) => r.read(buf),
            Self::Xz(r) => r.read(buf),
            Self::Lzma(r) => r.read(buf),
            Self::Zstd(r) => r.read(buf),
            Self::Brotli(r) => r.read(buf),
        }
    }
}

/// List codecs for the `sec codecs` command.
pub fn codec_table() -> Vec<serde_json::Value> {
    [
        StreamCodec::Store,
        StreamCodec::Gzip,
        StreamCodec::Bzip2,
        StreamCodec::Xz,
        StreamCodec::Lzma,
        StreamCodec::Zstd,
        StreamCodec::Brotli,
    ]
    .into_iter()
    .map(|codec| {
        let range = codec.level_range();
        serde_json::json!({
            "name": codec.name(),
            "default_level": if codec == StreamCodec::Store { None } else { Some(codec.default_level()) },
            "levels": range.map(|(lo, hi)| [lo, hi]),
            "zip": matches!(codec, StreamCodec::Store | StreamCodec::Bzip2 | StreamCodec::Xz | StreamCodec::Lzma | StreamCodec::Zstd),
        })
    })
    .collect()
}
