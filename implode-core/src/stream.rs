//! Streaming, cancellable, progress-reporting compression and decompression.
//!
//! [`crate::compress`] and [`crate::decompress`] are the *buffer* API: they take a `&[u8]`
//! and hand back a `Vec<u8>`, so peak memory is a function of the file size. These entry
//! points read and write in bounded windows instead, report progress as they go, and can
//! be cancelled.
//!
//! # Memory
//!
//! Both directions hold at most `workers + 2` chunks at a time, and a chunk is never
//! larger than the mode target ([`chunk_size`]): 2 MiB Fast, 4 MiB Balanced, 8 MiB
//! Neutron. Peak memory is therefore bounded by the thread count, not the file size.
//!
//! # The header problem
//!
//! The chunk table lives in the header, *before* the body, so an encoder that has not
//! finished reading its input cannot know the table. Three cases, in the order the API
//! prefers them:
//!
//! 1. **Length known, seekable writer** (a file): the chunk plan is known up front, so a
//!    placeholder header of the final size is written, the body is streamed after it, and
//!    the real header is written over the placeholder at the end. Nothing is buffered, and
//!    memory does not grow with the file. This is [`compress_stream_seek`], and it is what
//!    the CLI uses (it writes to a `.tmp` file and renames).
//! 2. **Length known, non-seekable writer** (a pipe, a socket): the compressed body is
//!    buffered in memory so the header can be written first. Bounded by
//!    [`Control::max_buffered_body`], default [`DEFAULT_MAX_BUFFERED_BODY`].
//! 3. **Length unknown**: even the chunk *count* is unknown until the input ends, so chunks
//!    are a fixed [`chunk_size`] and the body is buffered, with the same bound.
//!
//! Inputs at or below [`COMPACT_MAX_ORIGINAL`] (1 MiB) take the compact container, whose
//! header length depends on the *compressed* size, so they are handed to the buffer API
//! after being read — the buffer is then at most 1 MiB.
//!
//! No case changes the format. Cases 1-3 write exactly the bytes the buffer API writes for
//! the same chunk plan; `tests/streaming.rs` asserts that byte for byte.
//!
//! # Cancellation
//!
//! The token is checked between chunks, in both directions. Because a chunk is at most the
//! mode target, the delay between a set token and the returned [`Error::Cancelled`] is
//! bounded by the time to encode or decode one chunk. There is one exception worth naming:
//! a chunk written by the *buffer* API under `-j1` can be a whole file, and streaming that
//! file encodes it as one chunk, so cancelling late in it waits for that chunk. The stream
//! encoder avoids writing such files itself (see `stream_plan`).

use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::checksum::Xxh64;
use crate::format::{ChunkEntry, Header, COMPACT_MAX_ORIGINAL, FIXED_HEADER_LEN};
use crate::parallel::{
    assemble_header, assemble_passthrough_header, chunk_floor_bytes, chunk_size, header_bytes,
    merge_stats, plan_chunks_with, with_pool, worker_count, Chunk, ChunkEncoder, CompressOptions,
    CompressReport, DEFAULT_MAX_EXPANSION_RATIO,
};
use crate::pipeline::generic::{decode_chunk_with, Stats};
use crate::progress::ChunkProgress;
use crate::routing::{self, Route};
use crate::{Error, Mode, Result};

/// Default [`Control::max_buffered_body`]: 256 MiB.
///
/// Only reached by a non-seekable writer or an input of unknown length. 256 MiB is well
/// above the compressed size of any ordinary file (a 1 GB text file compresses to ~190 MB
/// here) and still small enough that a caller who forgot to say how long its input is does
/// not discover the mistake as an OOM.
pub const DEFAULT_MAX_BUFFERED_BODY: usize = 256 << 20;

/// The caller's cancel token, visible to the parse loops of the thread encoding a chunk.
///
/// A chunk is bounded (at most the mode's target size, 8 MiB), but Max mode parses it at
/// ~0.1 MB/s, so waiting for the chunk to finish would make cancel feel broken. The token is
/// installed per worker thread around a chunk encode; a parse loop that sees it set returns
/// what it has, and the caller turns that into [`Error::Cancelled`] because the container is
/// being discarded (the partial parse is never encoded).
pub(crate) mod cancel {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    thread_local! {
        static TOKEN: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    }

    /// Installs `token` for the current thread until dropped.
    pub(crate) struct Guard(Option<Arc<AtomicBool>>);

    impl Guard {
        pub(crate) fn install(token: Option<&Arc<AtomicBool>>) -> Self {
            Guard(TOKEN.with(|c| c.replace(token.cloned())))
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let prev = self.0.take();
            TOKEN.with(|c| *c.borrow_mut() = prev);
        }
    }

    /// True when the current thread's chunk encode has been cancelled.
    pub(crate) fn requested() -> bool {
        TOKEN.with(|c| {
            c.borrow()
                .as_ref()
                .map(|f| f.load(Ordering::Relaxed))
                .unwrap_or(false)
        })
    }
}

/// True when the chunk currently encoding on this thread has been cancelled. Cheap enough
/// (a thread-local lookup and a relaxed load) for the parsers to call every 16 KiB.
pub(crate) fn cancel_requested() -> bool {
    cancel::requested()
}

/// Progress snapshot, handed to [`Control`]'s callback after each chunk.
///
/// `bytes_in`/`bytes_out` count *uncompressed input* and *compressed output* for the
/// encoder, and *compressed input* and *decoded output* for the decoder — i.e. `bytes_in`
/// is always what has been read, `bytes_out` always what has been written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Bytes read from the source so far.
    pub bytes_in: u64,
    /// Bytes written to the sink so far.
    pub bytes_out: u64,
    /// Chunks finished. Monotonic, and equal to `chunks_total` when the run completes.
    pub chunks_done: u64,
    /// Total chunks, or `0` when it is not known yet (a compressor with an unsized input).
    pub chunks_total: u64,
}

/// The callback, cancellation token, thread limit and limits for a streaming run.
///
/// `Default` is the safe configuration: automatic threads, no progress callback, no
/// cancellation, [`DEFAULT_MAX_BUFFERED_BODY`] of body buffering, and the decode limits the
/// buffer API defaults to.
pub struct Control {
    progress: Option<Box<dyn FnMut(Progress) + Send>>,
    chunk_observer: Option<Arc<dyn Fn(ChunkProgress) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Worker threads; `0` means automatic (the rayon pool's size).
    pub threads: usize,
    /// Total input length in bytes, when the caller knows it.
    ///
    /// This is what lets the encoder use the same chunk plan as the buffer API (and so
    /// write byte-identical output) without reading ahead. `File` metadata, `Cursor::len`
    /// and an archiver's declared size all provide it; a pipe does not.
    pub input_len: Option<u64>,
    /// Cap on buffered compressed body for a non-seekable writer or unknown length.
    pub max_buffered_body: usize,
    /// Decode only: ceiling on `declared_output / compressed_body`.
    pub max_expansion_ratio: u32,
    /// Decode only: absolute ceiling on decoded bytes. `0` disables it.
    pub max_output_bytes: u64,
    /// Decode only: extra dictionaries the host can supply, by id.
    pub extra_dicts: Vec<(u32, Vec<u8>)>,
    /// Compress only: decode each chunk back and compare before writing it.
    pub verify: bool,
    /// Decode only: verify the container's checksum as the output streams past.
    pub verify_checksum: bool,
}

impl Default for Control {
    fn default() -> Self {
        Control {
            progress: None,
            chunk_observer: None,
            cancel: None,
            threads: 0,
            input_len: None,
            max_buffered_body: DEFAULT_MAX_BUFFERED_BODY,
            max_expansion_ratio: DEFAULT_MAX_EXPANSION_RATIO,
            max_output_bytes: 0,
            extra_dicts: Vec::new(),
            verify: false,
            verify_checksum: true,
        }
    }
}

impl std::fmt::Debug for Control {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Control")
            .field("progress", &self.progress.is_some())
            .field("chunk_observer", &self.chunk_observer.is_some())
            .field("cancel", &self.cancel.is_some())
            .field("threads", &self.threads)
            .field("input_len", &self.input_len)
            .field("max_buffered_body", &self.max_buffered_body)
            .field("max_expansion_ratio", &self.max_expansion_ratio)
            .field("max_output_bytes", &self.max_output_bytes)
            .field("verify", &self.verify)
            .field("verify_checksum", &self.verify_checksum)
            .finish()
    }
}

impl Control {
    /// Default control: auto threads, no callback, no cancellation.
    pub fn new() -> Control {
        Control::default()
    }

    /// Report progress after every chunk.
    pub fn with_progress(mut self, f: impl FnMut(Progress) + Send + 'static) -> Control {
        self.progress = Some(Box::new(f));
        self
    }

    /// Observe each chunk as its worker finishes encoding it.
    ///
    /// The callback is called from worker threads, so it must be `Send + Sync`.
    /// It runs before verification and writing, which is what makes a live
    /// dashboard possible without serialising the encoder.
    pub fn with_chunk_observer(
        mut self,
        f: impl Fn(ChunkProgress) + Send + Sync + 'static,
    ) -> Control {
        self.chunk_observer = Some(Arc::new(f));
        self
    }

    /// Cancel the run when the token is set. Returns [`Error::Cancelled`].
    pub fn with_cancel(mut self, token: Arc<AtomicBool>) -> Control {
        self.cancel = Some(token);
        self
    }

    /// Worker threads (`0` = automatic).
    pub fn with_threads(mut self, threads: usize) -> Control {
        self.threads = threads;
        self
    }

    /// Declare the input length, which unlocks byte-identical streaming output.
    pub fn with_input_len(mut self, len: u64) -> Control {
        self.input_len = Some(len);
        self
    }

    /// The cancellation token, for a caller that wants to hold its own handle.
    pub fn cancel_token(&self) -> Option<Arc<AtomicBool>> {
        self.cancel.clone()
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .is_some_and(|t| t.load(Ordering::Relaxed))
    }

    fn tick(&mut self, p: Progress) {
        if let Some(cb) = self.progress.as_mut() {
            cb(p);
        }
    }
}

/// What a streaming decompression did.
#[derive(Debug, Clone, Default)]
pub struct DecompressReport {
    /// Size of the original input, in bytes.
    pub original_size: u64,
    /// Size of the container, in bytes (header plus body).
    pub file_size: u64,
    /// Parsed header length, in bytes.
    pub header_len: u64,
    /// Number of chunks decoded.
    pub chunks: u64,
    /// Merged decoder counters.
    pub stats: Stats,
    /// Decode time in microseconds, excluding the caller's I/O waits as far as the
    /// operating system allows.
    pub decode_us: u64,
    /// Whether the container checksum was verified (`Control::verify_checksum`).
    pub checksum_verified: bool,
}

/// A writer that is also seekable. Rust has no `dyn Write + Seek`, so this is the trait
/// object the patched-header path is written against.
pub trait WriteSeek: Write + Seek {}
impl<T: Write + Seek> WriteSeek for T {}

/// Where the compressed body goes.
enum Out<'a> {
    /// Header written first as a placeholder, body streamed after it, header patched at
    /// the end. Only possible when the plan (and so the header length) is known up front.
    Patch { w: &'a mut dyn WriteSeek },
    /// Body accumulates in memory; header and body are written at the end.
    Buffer { w: &'a mut dyn Write, body: Vec<u8> },
}

impl Out<'_> {
    fn buffers(&self) -> bool {
        matches!(self, Out::Buffer { .. })
    }

    /// Write the placeholder header. A no-op when the body is buffered.
    fn pre_head(&mut self, head: &[u8]) -> Result<()> {
        if let Out::Patch { w } = self {
            w.write_all(head).map_err(io_error)?;
        }
        Ok(())
    }

    fn payload(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Out::Patch { w } => w.write_all(bytes).map_err(io_error)?,
            Out::Buffer { body, .. } => body.extend_from_slice(bytes),
        }
        Ok(())
    }

    fn body_len(&self) -> u64 {
        match self {
            // The placeholder is the header, not the body.
            Out::Patch { .. } => 0,
            Out::Buffer { body, .. } => body.len() as u64,
        }
    }

    /// Finish the container: patch the placeholder, or write header plus buffered body.
    fn finish(&mut self, head: &[u8]) -> Result<()> {
        match self {
            Out::Patch { w } => {
                w.seek(SeekFrom::Start(0)).map_err(io_error)?;
                w.write_all(head).map_err(io_error)?;
            }
            Out::Buffer { w, body } => {
                w.write_all(head).map_err(io_error)?;
                w.write_all(body).map_err(io_error)?;
            }
        }
        Ok(())
    }

    /// Write a complete container in one go, used by the tiny-input path.
    fn whole(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Out::Patch { w } => w.write_all(bytes).map_err(io_error)?,
            Out::Buffer { w, .. } => w.write_all(bytes).map_err(io_error)?,
        }
        Ok(())
    }
}

/// Compress `reader` into `writer`, streaming, with progress and cancellation.
///
/// The writer is not seekable, so the compressed body is buffered (bounded by
/// [`Control::max_buffered_body`]) and the header is written first. When the writer *is* a
/// file, prefer [`compress_stream_seek`]: it never buffers the body.
///
/// Set [`Control::input_len`] when the length is known. Without it the encoder cannot
/// reproduce the buffer API's chunk plan, and stops reporting `chunks_total`.
pub fn compress_stream<R: Read, W: Write>(
    reader: R,
    writer: W,
    opts: &CompressOptions,
    ctl: &mut Control,
) -> Result<CompressReport> {
    let mut w = writer;
    let mut out = Out::Buffer {
        w: &mut w,
        body: Vec::with_capacity(1 << 20),
    };
    compress_body(reader, &mut out, opts, ctl)
}

/// Compress `reader` into a seekable `writer` (a file), streaming.
///
/// With a known [`Control::input_len`] the header is written as a placeholder, the body
/// streams straight through, and the header is written over the placeholder at the end —
/// so memory is independent of the file size. With an unknown length the body is buffered
/// instead (bounded by [`Control::max_buffered_body`]).
pub fn compress_stream_seek<R: Read, W: Write + Seek>(
    reader: R,
    writer: W,
    opts: &CompressOptions,
    ctl: &mut Control,
) -> Result<CompressReport> {
    let mut w = writer;
    let mut out = if ctl.input_len.is_some() {
        Out::Patch { w: &mut w }
    } else {
        Out::Buffer {
            w: &mut w,
            body: Vec::with_capacity(1 << 20),
        }
    };
    compress_body(reader, &mut out, opts, ctl)
}

/// The chunk plan the streaming encoder uses.
///
/// Identical to the buffer API's plan whenever that plan already keeps chunks small, which
/// covers every multi-threaded run and any input at or below the mode target. The one
/// deliberate difference: the buffer API puts a `-j1` input in a *single* chunk, which for
/// a large file means holding all of it (and its ~10x LZ scratch) in memory. Streaming
/// re-tiles only past [`STREAM_ONE_CHUNK_MAX`], where one chunk would cost hundreds of
/// megabytes; up to that cap a single chunk is both smaller (no boundary loss, one set of
/// models) and still bounded. `IMPLODE_ONE_CHUNK` is a measurement escape hatch and is
/// left alone.
///
/// The cap is a size/time trade, not a format decision: every plan writes the same
/// container and decodes anywhere. 32 MiB keeps the LZ scratch under a few hundred
/// megabytes while covering the benchmark corpus (largest file 8 MiB) in one chunk.
const STREAM_ONE_CHUNK_MAX: usize = 32 << 20;

fn stream_plan(
    total: usize,
    mode: Mode,
    threads: usize,
    max_speed: bool,
    fast_decode: bool,
) -> Vec<Chunk> {
    // Photon is intentionally chunked: streaming wants short independently decodable
    // blocks, browsing wants a seekable chunk table. The codec stays the same.
    if mode.is_photon() {
        // No floor: `Some(floor)` triggers the one-chunk policy above.
        return plan_chunks_with(total, mode, threads, None);
    }
    if fast_decode {
        return crate::parallel::plan_chunks_fast(
            total,
            crate::parallel::FAST_DECODE_CHUNK,
            threads,
        );
    }
    let one_chunk_forced = std::env::var_os("IMPLODE_ONE_CHUNK").is_some();
    // Up to the memory cap, one chunk beats the chunk plan on BOTH axes now that the
    // DP can use the idle workers: windowed parsing keeps near-full-chunk ratio
    // (enwik8 +2 B, linux +54 B at -j8 on 8 MiB) while chunks pay a boundary + table
    // cost (+2.8 % / +7.5 % on the same files). `--max-speed` keeps the old
    // chunks-for-throughput behaviour; `IMPLODE_ONE_CHUNK` stays an explicit escape.
    if !max_speed && !one_chunk_forced && total <= STREAM_ONE_CHUNK_MAX {
        return vec![Chunk {
            offset: 0,
            len: total,
        }];
    }
    let plan = plan_chunks_with(total, mode, threads, chunk_floor_bytes(mode, max_speed));
    if plan.len() == 1 && total > STREAM_ONE_CHUNK_MAX && !one_chunk_forced {
        return plan_chunks_with(total, mode, 0, Some(STREAM_ONE_CHUNK_MAX));
    }
    plan
}

fn compress_body<R: Read>(
    mut reader: R,
    out: &mut Out<'_>,
    opts: &CompressOptions,
    ctl: &mut Control,
) -> Result<CompressReport> {
    let t0 = Instant::now();
    let target = if opts.fast_decode {
        crate::parallel::FAST_DECODE_CHUNK
    } else {
        chunk_size(opts.mode)
    };

    // --- tiny inputs: the compact container needs the compressed size, so buffer them ---
    //
    // At most COMPACT_MAX_ORIGINAL bytes, so this cannot be the path that eats memory.
    if let Some(total) = ctl.input_len {
        if total <= COMPACT_MAX_ORIGINAL {
            let mut all = Vec::with_capacity(total as usize);
            read_to_len(&mut reader, &mut all, total as usize)?;
            // Anything past the declared length means the caller lied about the size.
            let mut extra = Vec::new();
            if read_up_to(&mut reader, &mut extra, 1)? != 0 {
                return Err(Error::Format(format!(
                    "input is longer than the {} bytes the caller declared",
                    total
                )));
            }
            let (file, report) = crate::parallel::compress(&all, opts)?;
            out.pre_head(&[])?;
            out.whole(&file)?;
            ctl.tick(Progress {
                bytes_in: total,
                bytes_out: file.len() as u64,
                chunks_done: report.chunks as u64,
                chunks_total: report.chunks as u64,
            });
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            return Ok(report);
        }
    }

    // --- read enough to route and pick a dictionary ---
    //
    // `routing::route` only ever looks at the first SNIFF_LEN bytes and `select_dict` at the
    // first DICT_TRIAL_PREFIX, both far below one chunk, so the decisions made here are the
    // decisions the buffer API makes on the whole input.
    let first_want = match ctl.input_len {
        Some(total) => {
            stream_plan(
                total as usize,
                opts.mode,
                ctl.threads,
                opts.max_speed,
                opts.fast_decode,
            )[0]
            .len
        }
        None => target,
    };
    let mut first: Vec<u8> = Vec::with_capacity(first_want.min(1 << 20));
    let _got_first = read_up_to(&mut reader, &mut first, first_want)?;
    let route = routing::route(&opts.name, &first);
    let dict = if opts.auto_dict && opts.dict.is_empty() {
        crate::parallel::select_dict(&first, opts)
    } else {
        opts.dict.clone()
    };

    let mut hasher = Xxh64::new();
    hasher.update(&first);

    // --- passthrough: wrap verbatim, one chunk, still streamed ---
    if route.passthrough {
        let total = match ctl.input_len {
            Some(t) => t,
            None => {
                // The body is the input, so its length has to be known to write the header
                // first; without it, buffer the whole thing and accept the bound.
                let mut rest = Vec::new();
                read_up_to(&mut reader, &mut rest, usize::MAX - first.len())?;
                first.extend_from_slice(&rest);
                first.len() as u64
            }
        };
        let header = assemble_passthrough_header(&route, opts, total, hasher.finish());
        let head = header_bytes(&header)?;
        out.pre_head(&head)?;
        if ctl.max_buffered_body > 0
            && out.buffers()
            && out.body_len() as usize > ctl.max_buffered_body
        {
            return Err(Error::TooLarge(format!(
                "buffered body over the {} byte limit (Control::max_buffered_body); use \
                 compress_stream_seek with a known input length",
                ctl.max_buffered_body
            )));
        }
        let mut written = first.len() as u64;
        out.payload(&first)?;
        let mut bytes_out = head.len() as u64 + written;
        ctl.tick(Progress {
            bytes_in: written,
            bytes_out,
            chunks_done: 1,
            chunks_total: 1,
        });
        loop {
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mut block: Vec<u8> = Vec::with_capacity(1 << 20);
            let n = read_up_to(&mut reader, &mut block, 1 << 20)?;
            if n == 0 {
                break;
            }
            hasher.update(&block);
            written += n as u64;
            if let Some(total) = ctl.input_len {
                if written > total {
                    return Err(Error::Format(format!(
                        "input is longer than the {total} bytes the caller declared"
                    )));
                }
            }
            if ctl.max_buffered_body > 0
                && out.buffers()
                && out.body_len() as usize > ctl.max_buffered_body
            {
                return Err(Error::TooLarge(format!(
                    "buffered body over the {} byte limit (Control::max_buffered_body)",
                    ctl.max_buffered_body
                )));
            }
            out.payload(&block)?;
            bytes_out = head.len() as u64 + written;
            ctl.tick(Progress {
                bytes_in: written,
                bytes_out,
                chunks_done: 1,
                chunks_total: 1,
            });
        }
        if written != total {
            return Err(Error::Format(format!(
                "passthrough body is {written} bytes, the header declares {total}"
            )));
        }
        let header = assemble_passthrough_header(&route, opts, total, hasher.finish());
        let head = header_bytes(&header)?;
        out.finish(&head)?;
        return Ok(CompressReport {
            route,
            original_size: total as usize,
            file_size: head.len() + written as usize,
            header_len: head.len(),
            chunks: 1,
            stats: Stats {
                stored_raw: true,
                coded_bytes: total,
                ..Default::default()
            },
            compress_us: t0.elapsed().as_micros() as u64,
            verify_us: 0,
            threads: 1,
            verified: true,
        });
    }

    // --- the real path ---
    let plan = ctl.input_len.map(|t| {
        stream_plan(
            t as usize,
            opts.mode,
            ctl.threads,
            opts.max_speed,
            opts.fast_decode,
        )
    });
    let plan_len = plan.as_ref().map(|p| p.len()).unwrap_or(usize::MAX);
    let nthreads = worker_count(ctl.threads, plan_len);
    let total_for_ldm = ctl.input_len.map(|t| t as usize);
    let enc = ChunkEncoder::new(
        route.content,
        opts,
        &dict,
        plan_len == 1,
        nthreads,
        total_for_ldm.unwrap_or(target),
    );
    // Placeholder: same chunk count and the same TLVs as the final header, so it is exactly
    // as long, which is all the patch at the end needs.
    let placeholder = assemble_header(
        &route,
        opts,
        &dict,
        ctl.input_len.unwrap_or(0),
        0,
        0,
        plan.as_ref()
            .map(|p| {
                p.iter()
                    .map(|c| ChunkEntry {
                        original_offset: c.offset as u64,
                        original_size: c.len as u32,
                        compressed_size: 0,
                    })
                    .collect()
            })
            .unwrap_or_default(),
        &Stats::default(),
        0,
    );
    let placeholder_head = header_bytes(&placeholder)?;
    out.pre_head(&placeholder_head)?;

    let mut chunks: Vec<ChunkEntry> = Vec::with_capacity(plan_len.min(1 << 16));
    let mut stats = Stats::default();
    let mut extra_flags = 0u8;
    let mut body_len = 0u64;
    let mut bytes_in = first.len() as u64;
    let mut offset = 0usize;
    // One even round of workers per window. `workers + 2` is the bound on chunks in flight,
    // but a window of exactly `workers` keeps rayon's split even: a 14-item window on 12
    // workers leaves two workers doing a second chunk after the rest idle, which measured
    // as a ~3x slowdown on 1 GB versus the buffer API's whole-plan parallel iterator.
    let window = nthreads.max(1);
    let mut pending: Option<Vec<u8>> = Some(std::mem::take(&mut first));

    loop {
        if ctl.is_cancelled() {
            return Err(Error::Cancelled);
        }
        // --- read a window of chunk inputs, at most `workers + 2` in flight ---
        let mut inputs: Vec<Vec<u8>> = Vec::with_capacity(window);
        if let Some(f) = pending.take() {
            inputs.push(f);
        }
        while inputs.len() < window {
            let idx = chunks.len() + inputs.len();
            let want = match &plan {
                Some(p) => {
                    if idx >= p.len() {
                        break;
                    }
                    p[idx].len
                }
                None => target,
            };
            let mut buf: Vec<u8> = Vec::with_capacity(want.min(1 << 20));
            let got = read_up_to(&mut reader, &mut buf, want)?;
            if got == 0 {
                break;
            }
            bytes_in += got as u64;
            hasher.update(&buf);
            let short = got < want;
            inputs.push(buf);
            if short {
                break;
            }
        }
        if inputs.is_empty() {
            break;
        }
        if let Some(total) = ctl.input_len {
            if bytes_in > total {
                return Err(Error::Format(format!(
                    "input is longer than the {total} bytes the caller declared"
                )));
            }
        }
        if ctl.max_buffered_body > 0 && out.buffers() {
            let buffered = out.body_len() as usize + inputs.iter().map(|b| b.len()).sum::<usize>();
            if buffered > ctl.max_buffered_body {
                return Err(Error::TooLarge(format!(
                    "buffered body over the {} byte limit (Control::max_buffered_body); use \
                     compress_stream_seek with a known input length",
                    ctl.max_buffered_body
                )));
            }
        }
        let n_in = inputs.len();
        // --- encode in parallel ---
        // The cancel token rides along per thread so the parse loops can stop mid-chunk;
        // without it a Max-mode chunk (up to 8 MiB at ~0.1 MB/s) would keep a cancelled run
        // alive for a minute. The parse returns what it has and `encode` turns that into
        // `Error::Cancelled`.
        let token = ctl.cancel.clone();
        let observer = ctl.chunk_observer.clone();
        let chunk_base = chunks.len() as u64;
        let chunk_total = if plan_len == usize::MAX {
            0
        } else {
            plan_len as u64
        };
        let encode_one = |(index, b): (usize, &Vec<u8>)| {
            let _guard = cancel::Guard::install(token.as_ref());
            let (payload, stats, flags) = enc.encode(b)?;
            if let Some(observer) = observer.as_ref() {
                observer(ChunkProgress {
                    index: chunk_base + index as u64,
                    chunks_total: chunk_total,
                    input_bytes: b.len() as u64,
                    output_bytes: payload.len() as u64,
                });
            }
            Ok((payload, stats, flags))
        };
        let encoded: Vec<Result<(Vec<u8>, Stats, u8)>> = if nthreads > 1 && n_in > 1 {
            use rayon::prelude::*;
            with_pool(nthreads, || {
                inputs
                    .par_iter()
                    .enumerate()
                    .map(|(index, b)| encode_one((index, b)))
                    .collect()
            })
        } else {
            inputs
                .iter()
                .enumerate()
                .map(|(index, b)| encode_one((index, b)))
                .collect()
        };
        // --- verify and write in order ---
        for (j, r) in encoded.into_iter().enumerate() {
            let (payload, st, flag_bits) = r?;
            let seq = chunks.len();
            if ctl.verify {
                let (back, _) = decode_chunk_with(&payload, enc.dict(), false)?;
                if back != inputs[j] {
                    return Err(Error::Internal(format!(
                        "streamed chunk {seq} did not round-trip ({} bytes in, {} out)",
                        inputs[j].len(),
                        back.len()
                    )));
                }
            }
            chunks.push(ChunkEntry {
                original_offset: offset as u64,
                original_size: inputs[j].len() as u32,
                compressed_size: payload.len() as u32,
            });
            offset += inputs[j].len();
            extra_flags |= flag_bits;
            merge_stats(&mut stats, &st);
            out.payload(&payload)?;
            body_len += payload.len() as u64;
            ctl.tick(Progress {
                bytes_in,
                bytes_out: placeholder_head.len() as u64 + body_len,
                chunks_done: chunks.len() as u64,
                chunks_total: plan_len as u64,
            });
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
        }
        if let Some(total) = ctl.input_len {
            if bytes_in == total {
                break;
            }
        }
    }

    if let Some(total) = ctl.input_len {
        if bytes_in != total {
            return Err(Error::Format(format!(
                "input ended after {bytes_in} bytes, caller declared {total}"
            )));
        }
    }
    let header = assemble_header(
        &route,
        opts,
        &dict,
        bytes_in,
        body_len,
        hasher.finish(),
        chunks,
        &stats,
        extra_flags,
    );
    let head = header_bytes(&header)?;
    if !out.buffers() && head.len() != placeholder_head.len() {
        return Err(Error::Internal(format!(
            "placeholder header was {} bytes, final header is {}",
            placeholder_head.len(),
            head.len()
        )));
    }
    out.finish(&head)?;
    let chunks_out = header.chunks.len();
    Ok(CompressReport {
        route,
        original_size: bytes_in as usize,
        file_size: head.len() + body_len as usize,
        header_len: head.len(),
        chunks: chunks_out,
        stats,
        compress_us: t0.elapsed().as_micros() as u64,
        verify_us: 0,
        threads: nthreads,
        verified: ctl.verify,
    })
}

/// Decompress a `.vdx` stream into `writer`, streaming, with progress and cancellation.
///
/// Decode needs no seeking: the chunk table is in the header and payloads follow it in
/// table order. Memory is bounded by `workers + 2` chunks regardless of the file size, and
/// the declared output size is checked against [`Control::max_expansion_ratio`] and
/// [`Control::max_output_bytes`] *before* anything is allocated, so a hostile container
/// fails instead of eating memory or disk. The running total is re-checked as chunks land,
/// which is what actually bounds what reaches the writer.
pub fn decompress_stream<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    ctl: &mut Control,
) -> Result<DecompressReport> {
    let t0 = Instant::now();
    let (header, head_len) = read_header(&mut reader)?;

    // --- passthrough: the body is the original file, so just copy it ---
    if header.is_passthrough() {
        if let Some(c) = header.chunks.first() {
            if c.original_offset != 0 || c.compressed_size as u64 != header.compressed_size {
                return Err(Error::Format(
                    "passthrough container does not describe one whole-body chunk".into(),
                ));
            }
        }
        check_output_limits(&header, header.compressed_size, ctl)?;
        let mut hasher = Xxh64::new();
        let mut copied = 0u64;
        let mut bytes_in = head_len as u64;
        loop {
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let mut block: Vec<u8> = Vec::with_capacity(1 << 20);
            let n = read_up_to(&mut reader, &mut block, 1 << 20)?;
            if n == 0 {
                break;
            }
            bytes_in += n as u64;
            copied += n as u64;
            if copied > header.compressed_size {
                return Err(Error::Format(format!(
                    "passthrough body is longer than the {} bytes the header declares",
                    header.compressed_size
                )));
            }
            hasher.update(&block);
            writer.write_all(&block).map_err(io_error)?;
            ctl.tick(Progress {
                bytes_in,
                bytes_out: copied,
                chunks_done: 0,
                chunks_total: 1,
            });
        }
        if copied != header.compressed_size {
            return Err(Error::Format(format!(
                "passthrough body is {copied} bytes, the header declares {}",
                header.compressed_size
            )));
        }
        check_checksum(&header, hasher.finish(), ctl)?;
        return Ok(DecompressReport {
            original_size: header.original_size,
            file_size: head_len as u64 + copied,
            header_len: head_len as u64,
            chunks: 1,
            stats: Stats::default(),
            decode_us: t0.elapsed().as_micros() as u64,
            checksum_verified: ctl.verify_checksum,
        });
    }

    let n = header.chunks.len();
    check_table_tiles(&header)?;
    let declared_total: u64 = header.chunks.iter().map(|c| c.original_size as u64).sum();
    check_output_limits(&header, declared_total, ctl)?;
    let dict = crate::parallel::resolve_dictionary(&header, &ctl.extra_dicts)?;
    crate::parallel::check_dict_fingerprint(&header, &dict)?;

    // One chunk cannot use inter-chunk parallelism, but it can still afford the
    // metadata producer. Asking for all CPUs as "chunk workers" made the pipe gate
    // false and forced the inline loop, which was the slowest decode path.
    let nthreads = if n == 1 {
        1
    } else {
        worker_count(ctl.threads, n)
    };
    let pipe_meta = nthreads * 2
        <= std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
        && header.original_size >= (1 << 20);
    let mut hasher = Xxh64::new();
    let mut stats = Stats::default();
    let mut bytes_in = head_len as u64;
    let mut bytes_out = 0u64;

    // Sliding in-order pipeline: pool workers decode up to `nthreads + 2` chunks ahead
    // while this thread reads payloads, then hashes and writes finished chunks in table
    // order. Writing overlaps decoding, and one slow chunk no longer stalls a whole
    // window of finished ones.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(nthreads.max(1))
        .build()
        .map_err(|e| Error::Internal(format!("decode thread pool: {e}")))?;
    let inflight = nthreads.max(1) + 2;
    let dict = &dict;
    pool.in_place_scope(|scope| -> Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<Vec<u8>>)>();
        let mut ready: std::collections::BTreeMap<usize, Result<Vec<u8>>> = Default::default();
        let mut next_read = 0usize;
        for next_write in 0..n {
            if ctl.is_cancelled() {
                return Err(Error::Cancelled);
            }
            // --- keep the workers fed ---
            while next_read < n && next_read < next_write + inflight {
                let c = &header.chunks[next_read];
                let mut buf: Vec<u8> = Vec::new();
                read_to_len(&mut reader, &mut buf, c.compressed_size as usize).map_err(
                    |e| match e {
                        Error::Format(_) => Error::Format(format!(
                            "body ends inside chunk {next_read} (wanted {} bytes)",
                            c.compressed_size
                        )),
                        other => other,
                    },
                )?;
                bytes_in += buf.len() as u64;
                let tx = tx.clone();
                let i = next_read;
                scope.spawn(move |_| {
                    let r = decode_chunk_with(&buf, dict, pipe_meta).map(|(d, _)| d);
                    let _ = tx.send((i, r));
                });
                next_read += 1;
            }
            // --- write chunk `next_write` once it lands ---
            let out = loop {
                if let Some(r) = ready.remove(&next_write) {
                    break r?;
                }
                let (i, r) = rx
                    .recv()
                    .map_err(|_| Error::Internal("decode worker vanished".into()))?;
                ready.insert(i, r);
            };
            let want = header.chunks[next_write].original_size as usize;
            if out.len() != want {
                return Err(Error::CorruptStream(format!(
                    "chunk {next_write} decoded to {} bytes, table says {want}",
                    out.len()
                )));
            }
            bytes_out += out.len() as u64;
            if ctl.max_output_bytes > 0 && bytes_out > ctl.max_output_bytes {
                return Err(Error::TooLarge(format!(
                    "decoded output passed the {} byte limit (Control::max_output_bytes)",
                    ctl.max_output_bytes
                )));
            }
            hasher.update(&out);
            writer.write_all(&out).map_err(io_error)?;
            ctl.tick(Progress {
                bytes_in,
                bytes_out,
                chunks_done: (next_write + 1) as u64,
                chunks_total: n as u64,
            });
        }
        if ctl.is_cancelled() {
            return Err(Error::Cancelled);
        }
        Ok(())
    })?;

    if bytes_out != header.original_size {
        return Err(Error::Format(format!(
            "decoded {bytes_out} bytes, the header declares {}",
            header.original_size
        )));
    }
    check_checksum(&header, hasher.finish(), ctl)?;
    Ok(DecompressReport {
        original_size: header.original_size,
        file_size: bytes_in,
        header_len: head_len as u64,
        chunks: n as u64,
        stats: std::mem::take(&mut stats),
        decode_us: t0.elapsed().as_micros() as u64,
        checksum_verified: ctl.verify_checksum,
    })
}

fn check_checksum(header: &Header, got: u64, ctl: &Control) -> Result<()> {
    if ctl.verify_checksum && got != header.checksum {
        return Err(Error::CorruptStream(format!(
            "checksum mismatch: stream hashes to {got:#018x}, header says {:#018x}",
            header.checksum
        )));
    }
    Ok(())
}

/// The chunk table has to tile the original input, because chunks are written in table
/// order. Same contract (and same message) the buffer decoder enforces.
fn check_table_tiles(header: &Header) -> Result<()> {
    let declared_total: u64 = header.chunks.iter().map(|c| c.original_size as u64).sum();
    if declared_total != header.original_size {
        return Err(Error::Format(format!(
            "chunk table covers {declared_total} original bytes but the header declares {}",
            header.original_size
        )));
    }
    let body_total: u64 = header.chunks.iter().map(|c| c.compressed_size as u64).sum();
    if body_total != header.compressed_size {
        return Err(Error::Format(format!(
            "chunk table covers {body_total} body bytes but the header declares {}",
            header.compressed_size
        )));
    }
    let mut at = 0u64;
    for (i, c) in header.chunks.iter().enumerate() {
        if c.original_size > crate::parallel::MAX_CHUNK_ORIGINAL {
            return Err(Error::TooLarge(format!(
                "chunk {i} declares {} original bytes; the writer never emits more than \
                 {} (MAX_CHUNK_ORIGINAL)",
                c.original_size,
                crate::parallel::MAX_CHUNK_ORIGINAL
            )));
        }
        if c.original_offset != at {
            return Err(Error::Format(format!(
                "chunk {i} starts at original offset {} but the previous chunk ends at {at}",
                c.original_offset
            )));
        }
        at += c.original_size as u64;
    }
    Ok(())
}

/// Check a declared output size against the caller's limits, before it drives anything.
fn check_output_limits(header: &Header, declared_total: u64, ctl: &Control) -> Result<()> {
    let body = header.compressed_size.max(1);
    if ctl.max_expansion_ratio > 0
        && declared_total > body.saturating_mul(ctl.max_expansion_ratio as u64)
    {
        return Err(Error::TooLarge(format!(
            "declared output of {declared_total} bytes is {}x the {body} byte body, over the \
             {}-x limit (Control::max_expansion_ratio)",
            declared_total / body,
            ctl.max_expansion_ratio
        )));
    }
    if ctl.max_output_bytes > 0 && declared_total > ctl.max_output_bytes {
        return Err(Error::TooLarge(format!(
            "declared output of {declared_total} bytes is over the {} byte limit \
             (Control::max_output_bytes)",
            ctl.max_output_bytes
        )));
    }
    Ok(())
}

/// Read a container header from a stream, returning it and its byte length.
fn read_header(reader: &mut impl Read) -> Result<(Header, usize)> {
    let mut head: Vec<u8> = Vec::with_capacity(FIXED_HEADER_LEN);
    read_to_len(reader, &mut head, 4)?;
    if head[..4] == crate::format::MAGIC {
        read_to_len(reader, &mut head, FIXED_HEADER_LEN)?;
        let header_len = u16::from_le_bytes([head[10], head[11]]) as usize;
        if header_len < FIXED_HEADER_LEN {
            return Err(Error::Format(format!(
                "header_len {header_len} is below the {FIXED_HEADER_LEN} byte fixed part"
            )));
        }
        read_to_len(reader, &mut head, header_len)?;
        let (header, used) = Header::from_bytes(&head)?;
        if used != header_len {
            return Err(Error::Format(format!(
                "header parses to {used} bytes, header_len says {header_len}"
            )));
        }
        return Ok((header, used));
    }
    if head[..2] == crate::format::COMPACT_MAGIC {
        // Compact headers are a handful of varints; feed bytes until one parses.
        loop {
            let mut one = [0u8; 1];
            let n = reader.read(&mut one).map_err(io_error)?;
            if n == 0 {
                return Err(Error::Format("truncated compact header".into()));
            }
            head.push(one[0]);
            if let Ok((header, used)) = Header::from_bytes(&head) {
                if used <= head.len() {
                    return Ok((header, used));
                }
            }
            if head.len() > 64 {
                return Err(Error::Format(
                    "compact header is not parseable within 64 bytes".into(),
                ));
            }
        }
    }
    Err(Error::BadMagic([head[0], head[1], head[2], head[3]]))
}

fn io_error(e: std::io::Error) -> Error {
    Error::Io {
        path: "<stream>".to_string(),
        source: e,
    }
}

/// Read exactly `len` bytes into `out` (which may already hold a prefix), appending.
fn read_to_len(r: &mut impl Read, out: &mut Vec<u8>, len: usize) -> Result<()> {
    if out.len() >= len {
        return Ok(());
    }
    let want = len - out.len();
    let got = read_up_to(r, out, want)?;
    if got != want {
        return Err(Error::Format(format!(
            "stream ended after {} bytes, wanted {}",
            out.len(),
            len
        )));
    }
    Ok(())
}

/// Read up to `want` bytes, appending to `out`. Returns how many were read; short only at
/// end of stream.
fn read_up_to(r: &mut impl Read, out: &mut Vec<u8>, want: usize) -> Result<usize> {
    let mut scratch = [0u8; 64 << 10];
    let mut total = 0usize;
    while total < want {
        let step = (want - total).min(scratch.len());
        match r.read(&mut scratch[..step]) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&scratch[..n]);
                total += n;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(io_error(e)),
        }
    }
    Ok(total)
}

/// Compress a whole buffer through the streaming encoder, for tests and for callers who
/// have the bytes already but want the streamed container's properties.
///
/// `input_len` is set for you; the writer is an in-memory buffer.
pub fn compress_stream_to_vec(
    data: &[u8],
    opts: &CompressOptions,
    ctl: &mut Control,
) -> Result<(Vec<u8>, CompressReport)> {
    if ctl.input_len.is_none() {
        ctl.input_len = Some(data.len() as u64);
    }
    let mut out = std::io::Cursor::new(Vec::<u8>::with_capacity(data.len() / 2 + 1024));
    let report = compress_stream_seek(data, &mut out, opts, ctl)?;
    Ok((out.into_inner(), report))
}

/// The route a streaming compression would take, for reporting without doing the work.
pub fn peek_route(name: &str, prefix: &[u8]) -> Route {
    routing::route(name, prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mode;
    use std::io::Cursor;

    fn text(n: usize) -> Vec<u8> {
        let mut v = Vec::with_capacity(n);
        let mut i = 0u64;
        while v.len() < n {
            v.extend_from_slice(
                format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
            );
            i += 1;
        }
        v.truncate(n);
        v
    }

    /// Content whose window starts land inside a long single-byte run: the first
    /// token of a window is then `Rep0` (distance 1) while the decoder's global
    /// rep0 still points at the previous window's distance.
    fn rep0_at_window_start(n: usize) -> Vec<u8> {
        let block: Vec<u8> = (0..1024u32)
            .map(|i| ((i.wrapping_mul(2654435761) >> 13) as u8).wrapping_mul(37))
            .collect();
        let mut v = Vec::with_capacity(n + 8192);
        while v.len() < n {
            v.extend_from_slice(&block);
            v.extend(std::iter::repeat_n(b'Z', 6000));
        }
        v.truncate(n);
        v
    }

    #[test]
    fn j1_keeps_medium_inputs_in_one_chunk_and_bounds_large_ones() {
        // Up to the cap a serial stream pays one set of models, not two.
        assert_eq!(
            stream_plan(8 << 20, Mode::Balanced, 1, false, false).len(),
            1
        );
        assert_eq!(
            stream_plan(STREAM_ONE_CHUNK_MAX, Mode::Balanced, 1, false, false).len(),
            1
        );
        // Past it, chunks are bounded but still far larger than the mode target.
        let p = stream_plan(
            STREAM_ONE_CHUNK_MAX + (1 << 20),
            Mode::Balanced,
            1,
            false,
            false,
        );
        assert!(p.len() >= 2);
        assert!(p.iter().all(|c| c.len <= STREAM_ONE_CHUNK_MAX));
    }

    /// A single-chunk input (below the 4 MiB Balanced chunk) used to be window-parsed
    /// with automatic threads, and `Rep0` tokens at a window start resolved against
    /// the wrong distance: the archive decoded to the right length with the wrong bytes.
    /// The checksum caught it, but only because Voidex verifies.
    #[test]
    fn fast_decode_plan_never_takes_the_one_chunk_shortcut() {
        let total = 8 << 20;
        let p = stream_plan(total, Mode::Neutron, 0, false, true);
        assert!(p.len() >= 4);
        assert_eq!(p.iter().map(|c| c.len).sum::<usize>(), total);
        assert!(p
            .iter()
            .all(|c| c.len <= crate::parallel::FAST_DECODE_CHUNK));
    }

    #[test]
    fn single_chunk_with_auto_threads_roundtrips() {
        let data = rep0_at_window_start(3 << 20);
        for threads in [0usize, 2, 4, 8] {
            let mut out = Cursor::new(Vec::new());
            let mut opts = CompressOptions::new(Mode::Balanced, 0);
            opts.name = "probe.bin".into();
            opts.threads = threads;
            let mut ctl = Control::new()
                .with_threads(threads)
                .with_input_len(data.len() as u64);
            let rep =
                compress_stream_seek(&mut Cursor::new(data.clone()), &mut out, &opts, &mut ctl)
                    .unwrap();
            assert_eq!(rep.chunks, 1, "the probe must stay a single chunk");
            let mut back = Vec::new();
            let mut ctl = Control::new();
            decompress_stream(Cursor::new(out.into_inner()), &mut back, &mut ctl)
                .unwrap_or_else(|e| panic!("threads={threads}: {e}"));
            assert_eq!(back.len(), data.len(), "threads={threads}");
            assert!(back == data, "threads={threads}: decoded bytes differ");
        }
    }

    #[test]
    fn streamed_output_is_byte_identical_to_the_buffer_api() {
        // Sizes that cross every interesting boundary: empty, the old tiny compact
        // threshold, the current 1 MiB compact limit and just past it, then multi-chunk.
        // Neutron's DP parse is far too slow for a debug build at 5 MiB, so the large
        // case is limited to the cheap modes; the plan and header paths it exercises are
        // mode-independent.
        let cases: &[(Mode, u8, usize)] = &[
            (Mode::Fast, 0, 0),
            (Mode::Fast, 0, 1),
            (Mode::Fast, 0, 1000),
            (Mode::Fast, 0, 10240),
            (Mode::Fast, 0, 10241),
            (Mode::Fast, 0, 1 << 20),
            (Mode::Fast, 0, (1 << 20) + 1),
            (Mode::Fast, 0, 5 << 20),
            (Mode::Balanced, 0, 10241),
            (Mode::Balanced, 0, (1 << 20) + 1),
            (Mode::Balanced, 0, 5 << 20),
            (Mode::Neutron, 0, 1000),
            (Mode::Neutron, 0, 10241),
        ];
        for &(mode, level, size) in cases {
            let data = text(size);
            let opts = CompressOptions {
                name: "sample.txt".into(),
                mode,
                level,
                threads: 4,
                ..Default::default()
            };
            let (want, _) = crate::parallel::compress(&data, &opts).unwrap();
            let mut ctl = Control::new().with_threads(4).with_input_len(size as u64);
            let mut sink = std::io::Cursor::new(Vec::<u8>::new());
            compress_stream_seek(&data[..], &mut sink, &opts, &mut ctl).unwrap();
            let got = sink.into_inner();
            assert_eq!(got.len(), want.len(), "size {size} mode {mode:?}");
            assert_eq!(got, want, "size {size} mode {mode:?} level {level}");
        }
    }

    #[test]
    fn round_trip_through_streams() {
        let data = text(2 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 2,
            ..Default::default()
        };
        let mut ctl = Control::new();
        ctl.verify = true;
        let (file, report) = compress_stream_to_vec(&data, &opts, &mut ctl).unwrap();
        assert_eq!(report.original_size, data.len());
        assert!(report.verified, "per-chunk verify was requested");
        let mut back: Vec<u8> = Vec::with_capacity(data.len());
        let r = decompress_stream(&file[..], &mut back, &mut Control::new()).unwrap();
        assert_eq!(back, data);
        assert_eq!(r.original_size, data.len() as u64);
        assert!(r.checksum_verified);
    }

    #[test]
    fn progress_is_monotonic_and_total_is_known() {
        let data = text(9 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 0,
            threads: 2,
            ..Default::default()
        };
        let seen = Arc::new(std::sync::Mutex::new(Vec::<Progress>::new()));
        let sink_seen = seen.clone();
        let mut ctl = Control::new()
            .with_threads(2)
            .with_input_len(data.len() as u64)
            .with_progress(move |p| sink_seen.lock().unwrap().push(p));
        let (file, _) = compress_stream_to_vec(&data, &opts, &mut ctl).unwrap();
        let seen = seen.lock().unwrap().clone();
        assert!(!seen.is_empty(), "expected at least one progress tick");
        for w in seen.windows(2) {
            assert!(w[1].bytes_in >= w[0].bytes_in);
            assert!(w[1].bytes_out >= w[0].bytes_out);
            assert!(w[1].chunks_done >= w[0].chunks_done);
        }
        let last = *seen.last().unwrap();
        assert_eq!(last.bytes_in, data.len() as u64);
        assert_eq!(last.chunks_done, last.chunks_total);
        assert!(last.chunks_total > 0);
        assert!(last.bytes_out as usize <= file.len());
    }

    #[test]
    fn cancel_reaches_inside_a_single_chunk_parse() {
        // 4 MiB is one chunk with one thread (unknown length chunks at the 4 MiB target), so
        // there is no chunk boundary to notice the token at: the cancel has to reach the parse
        // loop. 25 ms is a fifth of the way into a release-mode parse (and 1 % of a debug one).
        let data = text(4 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 0,
            threads: 1,
            ..Default::default()
        };
        let token = Arc::new(AtomicBool::new(false));
        let t = token.clone();
        let waiter = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(25));
            t.store(true, Ordering::Relaxed);
        });
        let mut ctl = Control::new().with_threads(1).with_cancel(token);
        let mut sink = std::io::Cursor::new(Vec::<u8>::new());
        let err = compress_stream_seek(&data[..], &mut sink, &opts, &mut ctl).unwrap_err();
        waiter.join().unwrap();
        assert_eq!(err, Error::Cancelled);
        assert!(sink.into_inner().is_empty(), "a cancelled run wrote bytes");
    }

    #[test]
    fn cancel_stops_the_run() {
        let data = text(5 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 1,
            ..Default::default()
        };
        let token = Arc::new(AtomicBool::new(false));
        let t = token.clone();
        let mut ctl = Control::new()
            .with_threads(1)
            .with_input_len(data.len() as u64)
            .with_cancel(token)
            .with_progress(move |p| {
                if p.chunks_done >= 1 {
                    t.store(true, Ordering::Relaxed);
                }
            });
        let mut sink = std::io::Cursor::new(Vec::<u8>::new());
        let err = compress_stream_seek(&data[..], &mut sink, &opts, &mut ctl).unwrap_err();
        assert_eq!(err, Error::Cancelled);
    }

    #[test]
    fn cancel_stops_a_decode() {
        let data = text(5 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 1,
            ..Default::default()
        };
        let (file, _) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        let token = Arc::new(AtomicBool::new(false));
        let t = token.clone();
        let mut ctl = Control::new()
            .with_threads(1)
            .with_cancel(token)
            .with_progress(move |p| {
                if p.chunks_done >= 1 {
                    t.store(true, Ordering::Relaxed);
                }
            });
        let mut back: Vec<u8> = Vec::new();
        let err = decompress_stream(&file[..], &mut back, &mut ctl).unwrap_err();
        assert_eq!(err, Error::Cancelled);
    }

    #[test]
    fn decode_limits_reject_a_declared_bomb_before_allocating() {
        let data = text(1 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 1,
            ..Default::default()
        };
        let (file, _) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        let mut ctl = Control::new().with_threads(1);
        ctl.max_output_bytes = 1024;
        let mut back: Vec<u8> = Vec::new();
        let err = decompress_stream(&file[..], &mut back, &mut ctl).unwrap_err();
        assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");
        let mut ctl = Control::new().with_threads(1);
        ctl.max_expansion_ratio = 2;
        let err = decompress_stream(&file[..], &mut Vec::new(), &mut ctl).unwrap_err();
        assert!(matches!(err, Error::TooLarge(_)), "got {err:?}");
    }

    #[test]
    fn unknown_length_still_round_trips() {
        let data = text(9 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 2,
            ..Default::default()
        };
        let mut ctl = Control::new().with_threads(2);
        let mut sink = std::io::Cursor::new(Vec::<u8>::new());
        let report = compress_stream_seek(&data[..], &mut sink, &opts, &mut ctl).unwrap();
        let file = sink.into_inner();
        assert_eq!(report.original_size, data.len());
        assert!(
            report.chunks > 1,
            "12 MiB at a 4 MiB target is more than one chunk"
        );
        let mut back: Vec<u8> = Vec::new();
        decompress_stream(&file[..], &mut back, &mut Control::new()).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn passthrough_streams_and_round_trips() {
        // A gzip magic routes to passthrough: the bytes are wrapped, not recompressed.
        let mut data = vec![0x1f, 0x8b, 0x08, 0x00];
        data.extend_from_slice(&text(200_000));
        let opts = CompressOptions {
            name: "thing.gz".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 2,
            ..Default::default()
        };
        let (file, report) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        assert_eq!(report.chunks, 1);
        let (want, _) = crate::parallel::compress(&data, &opts).unwrap();
        assert_eq!(
            file, want,
            "passthrough streaming must match the buffer API"
        );
        let mut back: Vec<u8> = Vec::new();
        decompress_stream(&file[..], &mut back, &mut Control::new()).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn a_truncated_body_is_an_error_not_a_panic() {
        let data = text(2 << 20);
        let opts = CompressOptions {
            name: "sample.txt".into(),
            mode: Mode::Balanced,
            level: 1,
            threads: 1,
            ..Default::default()
        };
        let (file, _) = compress_stream_to_vec(&data, &opts, &mut Control::new()).unwrap();
        let short = &file[..file.len() - 10];
        let mut back: Vec<u8> = Vec::new();
        let err = decompress_stream(short, &mut back, &mut Control::new()).unwrap_err();
        assert!(!matches!(err, Error::Cancelled));
    }
}
