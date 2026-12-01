//! Differential encode/decode sweeps: the safety net for encoder changes.
//!
//! 0.4.0 shipped an encoder bug that produced the right *length* and the wrong
//! *bytes* for single-chunk inputs. Nothing in the test suite noticed, because
//! the tests that did decode used thread counts and sizes that never entered the
//! broken path; the container checksum only caught it when an application
//! decoded the file.
//!
//! So every encoder change is checked the blunt way: encode, decode, compare the
//! bytes. This module provides deterministic synthetic inputs and one-call
//! checks through both public APIs.
//!
//! * `examples/diff_sweep.rs` drives the full T0/T1 matrices.
//! * `tests/differential.rs` runs the small subset inside `cargo test`.
//!
//! Nothing here is on the wire; it is a development tool (`#[doc(hidden)]`).

use crate::dict::Dictionary;
use crate::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use crate::stream::{compress_stream_seek, decompress_stream, Control};
use crate::{Error, Mode, Result};
use std::io::Cursor;

/// The shapes a synthetic input can take. Each one stresses a different part of
/// the parse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pattern {
    /// Uniform random bytes: almost no matches, so the literal coder and the
    /// "no matches at all" path carry the chunk.
    Random,
    /// Short repeating motifs with long single-byte runs that straddle 64 KiB
    /// boundaries: repeat-offset slots, including the window-start case that
    /// 0.4.0 got wrong.
    Runs,
    /// English-like lines with repeated phrases at varied distances: the common
    /// case for real text, with matches deep in the repeat-offset history.
    Text,
}

impl Pattern {
    pub const ALL: [Pattern; 3] = [Pattern::Random, Pattern::Runs, Pattern::Text];

    pub fn name(self) -> &'static str {
        match self {
            Pattern::Random => "random",
            Pattern::Runs => "runs",
            Pattern::Text => "text",
        }
    }
}

#[inline]
fn rng(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

/// A deterministic input of exactly `len` bytes.
pub fn synthetic(pattern: Pattern, len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    match pattern {
        Pattern::Random => {
            let mut s = 0x2545_F491_4F6C_DD1Du64;
            while v.len() < len {
                let word = rng(&mut s).to_le_bytes();
                let take = (len - v.len()).min(word.len());
                v.extend_from_slice(&word[..take]);
            }
        }
        Pattern::Runs => {
            const BLOCK: usize = 64 << 10;
            let mut s = 0x9E37_79B9_7F4A_7C15u64;
            while v.len() < len {
                let motif_len = 1 + (rng(&mut s) % 8) as usize;
                let motif: Vec<u8> = (0..motif_len).map(|_| rng(&mut s) as u8).collect();
                let boundary = (v.len() / BLOCK + 1) * BLOCK;
                while v.len() < boundary && v.len() < len {
                    let i = v.len() % motif_len;
                    v.push(motif[i]);
                }
                // A run that starts before the boundary and ends after it: the next
                // window opens in the middle of a distance-1 match.
                let run = 1024 + (rng(&mut s) % 4096) as usize;
                let byte = rng(&mut s) as u8;
                for _ in 0..run {
                    if v.len() >= len {
                        break;
                    }
                    v.push(byte);
                }
            }
        }
        Pattern::Text => {
            const WORDS: [&str; 20] = [
                "the",
                "engine",
                "chunk",
                "stream",
                "header",
                "decode",
                "encode",
                "window",
                "parse",
                "match",
                "offset",
                "literal",
                "table",
                "buffer",
                "worker",
                "byte",
                "compression",
                "verification",
                "container",
                "format",
            ];
            let mut s = 0xDEAD_BEEF_CAFE_1234u64;
            let mut line = String::new();
            while v.len() < len {
                line.clear();
                let words = 6 + (rng(&mut s) % 10) as usize;
                for i in 0..words {
                    if i > 0 {
                        line.push(' ');
                    }
                    line.push_str(WORDS[(rng(&mut s) as usize) % WORDS.len()]);
                }
                line.push('\n');
                v.extend_from_slice(line.as_bytes());
                // A code-looking line every few lines: longer, repeated, and at a
                // distance that is neither the line length nor a power of two.
                if rng(&mut s).is_multiple_of(5) {
                    v.extend_from_slice(
                        b"    if let Some(chunk) = map.get(&key) { return chunk.len(); }\n",
                    );
                }
            }
            v.truncate(len);
        }
    }
    v
}

/// What one round trip produced.
#[derive(Clone, Copy, Debug, Default)]
pub struct Check {
    pub input: usize,
    pub container: usize,
    pub chunks: usize,
}

fn compare(label: &str, expected: &[u8], got: &[u8]) -> Result<()> {
    if expected == got {
        return Ok(());
    }
    let first = expected.iter().zip(got).position(|(a, b)| a != b);
    let differ = expected.iter().zip(got).filter(|(a, b)| a != b).count();
    Err(Error::Internal(format!(
        "{label}: decoded {} bytes for a {} byte input ({differ} differ, first at {first:?})",
        got.len(),
        expected.len()
    )))
}

/// Encode with the buffer API, decode with the buffer API, compare.
///
/// `verify` is off inside the check on purpose: the point is to exercise the
/// decoder independently, not to let the encoder's own round trip hide a defect.
pub fn check_buffer(data: &[u8], mode: Mode, level: u8, threads: usize) -> Result<Check> {
    let opts = CompressOptions {
        mode,
        level: level.min(9),
        threads,
        verify: false,
        dict: Dictionary::default(),
        name: "sweep.bin".into(),
        ..Default::default()
    };
    let (container, rep) = compress(data, &opts)?;
    if rep.original_size != data.len() {
        return Err(Error::Internal(format!(
            "report says {} input bytes, the input is {}",
            rep.original_size,
            data.len()
        )));
    }
    if rep.file_size != container.len() {
        return Err(Error::Internal(format!(
            "report says {} container bytes, the output is {}",
            rep.file_size,
            container.len()
        )));
    }
    let dopts = DecompressOptions {
        threads,
        verify_checksum: true,
        ..Default::default()
    };
    let (back, _) = decompress(&container, &dopts)?;
    compare(
        &format!("{mode:?} L{level} -j{threads} buffer"),
        data,
        &back,
    )?;
    Ok(Check {
        input: data.len(),
        container: container.len(),
        chunks: rep.chunks,
    })
}

/// Encode with `compress_stream_seek`, decode with `decompress_stream`, compare.
///
/// This is the path an archiver uses: it carries the declared input length, so it
/// must produce the same plan and the same bytes as the buffer API.
pub fn check_stream(data: &[u8], mode: Mode, level: u8, threads: usize) -> Result<Check> {
    let opts = CompressOptions {
        mode,
        level: level.min(9),
        threads,
        verify: false,
        dict: Dictionary::default(),
        name: "sweep.bin".into(),
        ..Default::default()
    };
    let mut out = Cursor::new(Vec::new());
    let mut ctl = Control::new()
        .with_threads(threads)
        .with_input_len(data.len() as u64);
    let rep = compress_stream_seek(&mut Cursor::new(data), &mut out, &opts, &mut ctl)?;
    let container = out.into_inner();
    if rep.file_size != container.len() {
        return Err(Error::Internal(format!(
            "stream report says {} bytes, the output is {}",
            rep.file_size,
            container.len()
        )));
    }
    let mut back = Vec::new();
    let mut ctl = Control::new().with_threads(threads);
    let drep = decompress_stream(Cursor::new(&container), &mut back, &mut ctl)?;
    if drep.file_size != container.len() as u64 {
        return Err(Error::CorruptStream(format!(
            "stream decoded {} container bytes, the file is {}",
            drep.file_size,
            container.len()
        )));
    }
    compare(
        &format!("{mode:?} L{level} -j{threads} stream"),
        data,
        &back,
    )?;
    Ok(Check {
        input: data.len(),
        container: container.len(),
        chunks: rep.chunks,
    })
}
