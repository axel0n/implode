//! Single-stream transcoding (`.tar.gz` -> `.tar.zst`, etc).

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::Arc;

use crate::codec::{Decoder, Encoder, StreamCodec};
use crate::error::{SecError, SecResult};
use crate::pipeline::pump;
use crate::pool::BufferPool;
use crate::progress::Progress;
use crate::sink::OutputSink;
use crate::stats::RunStats;

#[allow(clippy::too_many_arguments)]
pub fn transcode_stream(
    src: &Path,
    dst: &Path,
    input_codec: StreamCodec,
    output_codec: StreamCodec,
    level: i32,
    pool: &Arc<BufferPool>,
    progress: Option<&Progress>,
    stats: &mut RunStats,
    dry_run: bool,
) -> SecResult<()> {
    let file = File::open(src)?;
    let mut decoder = Decoder::new(input_codec, BufReader::with_capacity(1 << 20, file))?;

    let sink = if dry_run {
        OutputSink::counting()
    } else {
        OutputSink::file(File::create(dst)?)
    };
    let mut encoder = Encoder::new(output_codec, sink, level)?;

    let result = pump(&mut decoder, &mut encoder, pool, progress, true);
    let (payload, crc) = match result {
        Ok(pump_stats) => {
            stats.payload_bytes = pump_stats.payload_bytes;
            stats.chunks = pump_stats.chunks;
            (pump_stats.payload_bytes, Some(pump_stats.crc32))
        }
        Err(err) => {
            drop(encoder);
            if !dry_run {
                let _ = std::fs::remove_file(dst);
            }
            return Err(SecError::Io(err));
        }
    };

    let sink = encoder.finish()?;
    stats.output_bytes = sink.finish()?;
    stats.input_codec = input_codec.name().into();
    stats.output_codec = output_codec.name().into();
    stats.level = if output_codec == StreamCodec::Store {
        None
    } else {
        Some(level)
    };
    stats.payload_bytes = payload;
    stats.crc32 = crc;
    Ok(())
}

pub fn verify_stream(
    path: &Path,
    codec: StreamCodec,
    expected_crc: Option<u32>,
    expected_size: u64,
) -> SecResult<bool> {
    let Some(expected_crc) = expected_crc else {
        return Ok(true);
    };
    let file = File::open(path)?;
    let mut decoder = Decoder::new(codec, BufReader::with_capacity(1 << 20, file))?;
    let mut hasher = crc32fast::Hasher::new();
    let mut size = 0u64;
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok(size == expected_size && hasher.finalize() == expected_crc)
}
