use std::io::{Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::checksum::{seed_for, Xxh64};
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

pub const DEFAULT_MAX_BUFFERED_BODY: usize = 256 << 20;

pub(crate) mod cancel {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    thread_local! {
        static TOKEN: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
    }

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

    pub(crate) fn requested() -> bool {
        TOKEN.with(|c| {
            c.borrow()
                .as_ref()
                .map(|f| f.load(Ordering::Relaxed))
                .unwrap_or(false)
        })
    }
}

pub(crate) fn cancel_requested() -> bool {
    cancel::requested()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    pub bytes_in: u64,
    pub bytes_out: u64,
    pub chunks_done: u64,
    pub chunks_total: u64,
}

pub struct Control {
    progress: Option<Box<dyn FnMut(Progress) + Send>>,
    chunk_observer: Option<Arc<dyn Fn(ChunkProgress) + Send + Sync>>,
    cancel: Option<Arc<AtomicBool>>,
    pub threads: usize,
    pub input_len: Option<u64>,
    pub max_buffered_body: usize,
    pub max_expansion_ratio: u32,
    pub max_output_bytes: u64,
    pub extra_dicts: Vec<(u32, Vec<u8>)>,
    pub verify: bool,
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
    pub fn new() -> Control {
        Control::default()
    }

    pub fn with_progress(mut self, f: impl FnMut(Progress) + Send + 'static) -> Control {
        self.progress = Some(Box::new(f));
        self
    }

    pub fn with_chunk_observer(
        mut self,
        f: impl Fn(ChunkProgress) + Send + Sync + 'static,
    ) -> Control {
        self.chunk_observer = Some(Arc::new(f));
        self
    }

    pub fn with_cancel(mut self, token: Arc<AtomicBool>) -> Control {
        self.cancel = Some(token);
        self
    }

    pub fn with_threads(mut self, threads: usize) -> Control {
        self.threads = threads;
        self
    }

    pub fn with_input_len(mut self, len: u64) -> Control {
        self.input_len = Some(len);
        self
    }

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

#[derive(Debug, Clone, Default)]
pub struct DecompressReport {
    pub original_size: u64,
    pub file_size: u64,
    pub header_len: u64,
    pub chunks: u64,
    pub stats: Stats,
    pub decode_us: u64,
    pub checksum_verified: bool,
}

pub trait WriteSeek: Write + Seek {}
impl<T: Write + Seek> WriteSeek for T {}

enum Out<'a> {
    Patch { w: &'a mut dyn WriteSeek },
    Buffer { w: &'a mut dyn Write, body: Vec<u8> },
}

impl Out<'_> {
    fn buffers(&self) -> bool {
        matches!(self, Out::Buffer { .. })
    }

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
            Out::Patch { .. } => 0,
            Out::Buffer { body, .. } => body.len() as u64,
        }
    }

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

    fn whole(&mut self, bytes: &[u8]) -> Result<()> {
        match self {
            Out::Patch { w } => w.write_all(bytes).map_err(io_error)?,
            Out::Buffer { w, .. } => w.write_all(bytes).map_err(io_error)?,
        }
        Ok(())
    }
}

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

const STREAM_ONE_CHUNK_MAX: usize = 32 << 20;

fn stream_plan(
    total: usize,
    mode: Mode,
    threads: usize,
    max_speed: bool,
    fast_decode: bool,
) -> Vec<Chunk> {
    if fast_decode {
        return crate::parallel::plan_chunks_fast(
            total,
            crate::parallel::FAST_DECODE_CHUNK,
            threads,
        );
    }
    let one_chunk_forced = std::env::var_os("IMPLODE_ONE_CHUNK").is_some();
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

    if let Some(total) = ctl.input_len {
        if total <= COMPACT_MAX_ORIGINAL {
            let mut all = Vec::with_capacity(total as usize);
            read_to_len(&mut reader, &mut all, total as usize)?;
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

    let mut hasher = Xxh64::with_seed(seed_for(crate::format::FORMAT_VERSION));
    hasher.update(&first);

    if route.passthrough {
        let total = match ctl.input_len {
            Some(t) => t,
            None => {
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
    let window = nthreads.max(1);
    let mut pending: Option<Vec<u8>> = Some(std::mem::take(&mut first));

    loop {
        if ctl.is_cancelled() {
            return Err(Error::Cancelled);
        }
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

// i am rethinking this project
pub fn decompress_stream<R: Read, W: Write>(
    mut reader: R,
    mut writer: W,
    ctl: &mut Control,
) -> Result<DecompressReport> {
    let t0 = Instant::now();
    let (header, head_len) = read_header(&mut reader)?;

    if header.is_passthrough() {
        if let Some(c) = header.chunks.first() {
            if c.original_offset != 0 || c.compressed_size as u64 != header.compressed_size {
                return Err(Error::Format(
                    "passthrough container does not describe one whole-body chunk".into(),
                ));
            }
        }
        check_output_limits(&header, header.compressed_size, ctl)?;
        let mut hasher = Xxh64::with_seed(seed_for(header.version));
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
            return Err(Error::Truncated {
                have: copied,
                need: header.compressed_size,
            });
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
    let mut hasher = Xxh64::with_seed(seed_for(header.version));
    let mut stats = Stats::default();
    let mut bytes_in = head_len as u64;
    let mut bytes_out = 0u64;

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
            while next_read < n && next_read < next_write + inflight {
                let c = &header.chunks[next_read];
                let mut buf: Vec<u8> = Vec::new();
                read_to_len(&mut reader, &mut buf, c.compressed_size as usize)?;
                bytes_in += buf.len() as u64;
                let tx = tx.clone();
                let i = next_read;
                scope.spawn(move |_| {
                    let r = decode_chunk_with(&buf, dict, pipe_meta).map(|(d, _)| d);
                    let _ = tx.send((i, r));
                });
                next_read += 1;
            }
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
            if out.len() >= 1 << 20 {
                std::thread::scope(|s| {
                    s.spawn(|| hasher.update(&out));
                    writer.write_all(&out).map_err(io_error)
                })?;
            } else {
                hasher.update(&out);
                writer.write_all(&out).map_err(io_error)?;
            }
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
    if head[..2] == crate::format::COMPACT_MAGIC || head[..2] == crate::format::COMPACT_MAGIC_V2 {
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

fn read_to_len(r: &mut impl Read, out: &mut Vec<u8>, len: usize) -> Result<()> {
    if out.len() >= len {
        return Ok(());
    }
    let want = len - out.len();
    let got = read_up_to(r, out, want)?;
    if got != want {
        return Err(Error::Truncated {
            have: out.len() as u64,
            need: len as u64,
        });
    }
    Ok(())
}

fn read_up_to(r: &mut impl Read, out: &mut Vec<u8>, want: usize) -> Result<usize> {
    out.reserve(want.min(64 << 20));
    let before = out.len();
    r.by_ref()
        .take(want as u64)
        .read_to_end(out)
        .map_err(io_error)?;
    Ok(out.len() - before)
}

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
        assert_eq!(
            stream_plan(8 << 20, Mode::Balanced, 1, false, false).len(),
            1
        );
        assert_eq!(
            stream_plan(STREAM_ONE_CHUNK_MAX, Mode::Balanced, 1, false, false).len(),
            1
        );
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

    #[test]
    fn fast_decode_plan_never_takes_the_one_chunk_shortcut() {
        let total = 4 * crate::parallel::FAST_DECODE_CHUNK;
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
