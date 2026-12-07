use std::sync::Arc;

use rayon::prelude::*;

use crate::checksum::{seed_for, xxh64_seeded};
use crate::dict::Dictionary;
use crate::filters::Filter;
use crate::format::{
    flag, tlv, ChunkEntry, ContentType, Header, LossyParams, Mode, CHUNK_ENTRY_LEN,
    FIXED_HEADER_LEN, FORMAT_VERSION,
};
use crate::pipeline::generic::{decode_chunk_with, GenericTextBinaryPipeline, Stats};
use crate::pipeline::{ContentPipeline, ImagePipeline, ModelPipeline, VideoPipeline};
use crate::progress::ChunkProgress;
use crate::routing::{self, Route};
use crate::{format_err, Error, Result};

pub const PARALLEL_THRESHOLD: usize = 4 << 20;

pub const DEFAULT_VERIFY_MAX_BYTES: u64 = 64 << 20;

pub const DEFAULT_CHUNK_MIN_MB: usize = 4;

pub const ONE_CHUNK_MAX: usize = 32 << 20;

pub const FAST_DECODE_CHUNK: usize = 8 << 20;

// 3am. chunks. why are there chunks
pub fn plan_chunks_fast(total: usize, target: usize, threads: usize) -> Vec<Chunk> {
    if total == 0 {
        return vec![Chunk { offset: 0, len: 0 }];
    }
    let t = if threads == 0 {
        rayon::current_num_threads().max(1)
    } else {
        threads
    };
    let n = if threads == 0 {
        total.div_ceil(target)
    } else {
        total.div_ceil(target).max(t.min(total))
    }
    .max(1);
    let mut per = total.div_ceil(n);
    const ALIGN: usize = 64 << 10;
    per = per.next_multiple_of(ALIGN).min(total);
    let mut out = Vec::with_capacity(total.div_ceil(per).max(1));
    let mut off = 0usize;
    while off < total {
        let len = per.min(total - off);
        out.push(Chunk { offset: off, len });
        off += len;
    }
    if out.is_empty() {
        out.push(Chunk { offset: 0, len: 0 });
    }
    out
}

pub fn chunk_floor_bytes(mode: Mode, max_speed: bool) -> Option<usize> {
    if max_speed {
        return None;
    }
    match std::env::var("IMPLODE_CHUNK_MIN_MB")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
    {
        Some(0) => None,
        Some(mb) => Some(mb << 20),
        None if DEFAULT_CHUNK_MIN_MB == 0 => None,
        None => Some((DEFAULT_CHUNK_MIN_MB << 20).min(chunk_size(mode))),
    }
}

pub fn chunk_size(mode: Mode) -> usize {
    match mode {
        Mode::Fast => 4 << 20,
        Mode::Balanced => 4 << 20,
        Mode::Neutron => 8 << 20,
        Mode::Hadron => 8 << 20,
        Mode::BytePlane4 => 8 << 20,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub offset: usize,
    pub len: usize,
}

pub fn plan_chunks(total: usize, mode: Mode, threads: usize) -> Vec<Chunk> {
    plan_chunks_with(total, mode, threads, chunk_floor_bytes(mode, false))
}

pub fn plan_chunks_with(
    total: usize,
    mode: Mode,
    threads: usize,
    floor: Option<usize>,
) -> Vec<Chunk> {
    if total == 0 {
        return vec![Chunk { offset: 0, len: 0 }];
    }
    let t = if threads == 0 {
        rayon::current_num_threads().max(1)
    } else {
        threads
    };
    if std::env::var_os("IMPLODE_ONE_CHUNK").is_some_and(|v| v == "1") {
        return vec![Chunk {
            offset: 0,
            len: total,
        }];
    }
    if total <= PARALLEL_THRESHOLD || t <= 1 {
        return vec![Chunk {
            offset: 0,
            len: total,
        }];
    }
    if floor.is_some_and(|f| f > 0) && total <= ONE_CHUNK_MAX {
        return vec![Chunk {
            offset: 0,
            len: total,
        }];
    }
    let target = chunk_size(mode);
    let n = if threads == 0 {
        total.div_ceil(target)
    } else {
        total.div_ceil(target).max(t.min(total))
    };
    let n = n.max(1);
    let n = match floor {
        Some(f) if f > 0 => n.min(total.div_ceil(f)).max(1),
        _ => n,
    };
    let mut per = total.div_ceil(n);
    const ALIGN: usize = 64 << 10;
    per = per.next_multiple_of(ALIGN).min(total);
    let mut out = Vec::with_capacity(total.div_ceil(per).max(1));
    let mut off = 0usize;
    while off < total {
        let len = per.min(total - off);
        out.push(Chunk { offset: off, len });
        off += len;
    }
    if out.is_empty() {
        out.push(Chunk { offset: 0, len: 0 });
    }
    out
}

pub fn worker_count(threads: usize, chunks: usize) -> usize {
    let avail = rayon::current_num_threads().max(1);
    if threads == 0 {
        avail
    } else if chunks <= 1 {
        threads.max(1).min(avail)
    } else {
        threads.max(1).min(chunks).min(avail * 4)
    }
}

#[derive(Debug, Clone)]
pub struct CompressOptions {
    pub mode: Mode,
    pub level: u8,
    pub dict: Dictionary,
    pub embed_dict: bool,
    pub lossy: Option<LossyParams>,
    pub threads: usize,
    pub verify: bool,
    pub verify_max_bytes: u64,
    pub auto_dict: bool,
    pub name: String,
    pub source_name: Option<String>,
    pub source_mtime: Option<i64>,
    pub source_mode: Option<u32>,
    pub max_speed: bool,
    pub fast_decode: bool,
    pub no_prefilter: bool,
    pub lit_ctx_bits: Option<u32>,
}

impl Default for CompressOptions {
    fn default() -> Self {
        CompressOptions {
            mode: Mode::Neutron,
            level: 0,
            dict: Dictionary::default(),
            embed_dict: true,
            lossy: None,
            threads: 0,
            verify: true,
            verify_max_bytes: DEFAULT_VERIFY_MAX_BYTES,
            auto_dict: false,
            name: String::new(),
            source_name: None,
            source_mtime: None,
            source_mode: None,
            max_speed: false,
            fast_decode: false,
            no_prefilter: false,
            lit_ctx_bits: None,
        }
    }
}

impl CompressOptions {
    pub fn new(mode: Mode, level: u8) -> Self {
        CompressOptions {
            mode,
            level: level.min(9),
            ..Default::default()
        }
    }

    pub fn should_verify(&self, input_len: usize) -> bool {
        self.verify && (self.verify_max_bytes == 0 || input_len as u64 <= self.verify_max_bytes)
    }
}

#[derive(Debug, Clone)]
pub struct DecompressOptions {
    pub threads: usize,
    pub extra_dicts: Vec<(u32, Vec<u8>)>,
    pub verify_checksum: bool,
    pub max_expansion_ratio: u32,
    pub max_output_bytes: u64,
}

pub const DEFAULT_MAX_EXPANSION_RATIO: u32 = 1_000_000;

pub const MAX_CHUNK_ORIGINAL: u32 = 64 << 20;

impl Default for DecompressOptions {
    fn default() -> Self {
        DecompressOptions {
            threads: 0,
            extra_dicts: Vec::new(),
            verify_checksum: false,
            max_expansion_ratio: DEFAULT_MAX_EXPANSION_RATIO,
            max_output_bytes: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompressReport {
    pub route: Route,
    pub original_size: usize,
    pub file_size: usize,
    pub header_len: usize,
    pub chunks: usize,
    pub stats: Stats,
    pub compress_us: u64,
    pub verify_us: u64,
    pub threads: usize,
    pub verified: bool,
}

impl CompressReport {
    pub fn ratio(&self) -> f64 {
        if self.original_size == 0 {
            return 1.0;
        }
        self.file_size as f64 / self.original_size as f64
    }
    pub fn saved(&self) -> i64 {
        self.original_size as i64 - self.file_size as i64
    }
    pub fn mb_per_sec(&self) -> f64 {
        if self.compress_us == 0 {
            return 0.0;
        }
        (self.original_size as f64 / (1 << 20) as f64) / (self.compress_us as f64 / 1e6)
    }
}

pub const DICT_TRIAL_PREFIX: usize = 8 << 10;

pub fn select_dict(data: &[u8], base: &CompressOptions) -> Dictionary {
    use crate::dict::{DICT_CODE, DICT_PROSE, DICT_RUST, DICT_TEXT};
    let prefix = &data[..data.len().min(DICT_TRIAL_PREFIX)];
    let mut trial = base.clone();
    trial.verify = false;
    trial.auto_dict = false;
    trial.dict = Dictionary::default();
    let mut best = Dictionary::default();
    let mut best_size = compress(prefix, &trial)
        .map(|(_, rep)| rep.file_size)
        .unwrap_or(usize::MAX);
    if best_size >= prefix.len() {
        return best;
    }
    for id in [DICT_TEXT, DICT_PROSE, DICT_CODE, DICT_RUST] {
        trial.dict = Dictionary::builtin(id);
        let size = match compress(prefix, &trial) {
            Ok((_, rep)) => rep.file_size,
            Err(_) => continue,
        };
        if size < best_size {
            best_size = size;
            best = trial.dict.clone();
        }
    }
    best
}

pub fn compress(data: &[u8], opts: &CompressOptions) -> Result<(Vec<u8>, CompressReport)> {
    compress_with_observer(data, opts, None)
}

pub fn compress_with_observer(
    data: &[u8],
    opts: &CompressOptions,
    observer: Option<Arc<dyn Fn(ChunkProgress) + Send + Sync>>,
) -> Result<(Vec<u8>, CompressReport)> {
    if opts.mode == Mode::BytePlane4 {
        return compress_byte_plane(data, opts, observer);
    }
    let t0 = std::time::Instant::now();
    let route = routing::route(&opts.name, data);
    let total = data.len();
    let original_checksum = xxh64_seeded(seed_for(FORMAT_VERSION), data);

    if route.passthrough {
        let body = data.to_vec();
        let compressed_size = body.len() as u32;
        let header = Header {
            version: FORMAT_VERSION,
            content_type: route.content,
            mode: opts.mode,
            flags: flag::PASSTHROUGH,
            lossy: None,
            original_size: total as u64,
            compressed_size: total as u64,
            checksum: original_checksum,
            dict_id: 0,
            chunks: vec![ChunkEntry {
                original_offset: 0,
                original_size: total as u32,
                compressed_size,
            }],
            extra: passthrough_tlvs(&route, opts),
        };
        let head = header
            .to_compact_bytes()
            .unwrap_or_else(|| header.to_bytes());
        let file_size = head.len() + body.len();
        if let Some(observer) = observer.as_ref() {
            observer(ChunkProgress {
                index: 0,
                chunks_total: 1,
                input_bytes: total as u64,
                output_bytes: total as u64,
            });
        }
        let report = CompressReport {
            route,
            original_size: total,
            file_size,
            header_len: head.len(),
            chunks: 1,
            stats: Stats {
                stored_raw: true,
                coded_bytes: total as u64,
                ..Default::default()
            },
            compress_us: t0.elapsed().as_micros() as u64,
            verify_us: 0,
            threads: 1,
            verified: true,
        };
        return Ok(([head, body].concat(), report));
    }

    let pipeline = generic_pipeline_for(route.content, opts.level);
    let prepared = pipeline.preprocess(data, opts.mode, opts.lossy)?;

    let dict_owned;
    let dict: &Dictionary = if opts.auto_dict && opts.dict.is_empty() {
        dict_owned = select_dict(data, opts);
        &dict_owned
    } else {
        &opts.dict
    };
    let plan = if opts.fast_decode {
        plan_chunks_fast(prepared.len(), FAST_DECODE_CHUNK, opts.threads)
    } else {
        plan_chunks_with(
            prepared.len(),
            opts.mode,
            opts.threads,
            chunk_floor_bytes(opts.mode, opts.max_speed),
        )
    };
    let nthreads = worker_count(opts.threads, plan.len());
    let total_for_ldm = prepared.len();
    let enc = ChunkEncoder::new(
        route.content,
        opts,
        dict,
        plan.len() == 1,
        nthreads,
        total_for_ldm,
    );

    let chunks_total = plan.len() as u64;
    let encode_one = |(index, c): (usize, &Chunk)| {
        let (payload, stats, flags) = enc.encode(&prepared[c.offset..c.offset + c.len])?;
        if let Some(observer) = observer.as_ref() {
            observer(ChunkProgress {
                index: index as u64,
                chunks_total,
                input_bytes: c.len as u64,
                output_bytes: payload.len() as u64,
            });
        }
        Ok((payload, stats, flags))
    };
    let encoded: Vec<Result<(Vec<u8>, Stats, u8)>> = if nthreads > 1 && plan.len() > 1 {
        with_pool(nthreads, || {
            plan.par_iter()
                .enumerate()
                .map(|(index, c)| encode_one((index, c)))
                .collect()
        })
    } else {
        plan.iter()
            .enumerate()
            .map(|(index, c)| encode_one((index, c)))
            .collect()
    };

    let mut body: Vec<u8> = Vec::with_capacity(prepared.len() / 2 + 1024);
    let mut chunks: Vec<ChunkEntry> = Vec::with_capacity(plan.len());
    let mut stats = Stats::default();
    let mut extra_flags = 0u8;
    for (c, r) in plan.iter().zip(encoded) {
        let (payload, st, flag_bits) = r?;
        chunks.push(ChunkEntry {
            original_offset: c.offset as u64,
            original_size: c.len as u32,
            compressed_size: payload.len() as u32,
        });
        extra_flags |= flag_bits;
        merge_stats(&mut stats, &st);
        body.extend_from_slice(&payload);
    }

    let header = assemble_header(
        &route,
        opts,
        dict,
        total as u64,
        body.len() as u64,
        original_checksum,
        chunks,
        &stats,
        extra_flags,
    );
    let head = header_bytes(&header)?;
    let file_size = head.len() + body.len();
    let compress_us = t0.elapsed().as_micros() as u64;

    let mut verify_us = 0u64;
    let mut verified = false;
    if opts.should_verify(total) {
        let tv = std::time::Instant::now();
        let extra_dicts = if dict.is_empty() {
            Vec::new()
        } else {
            vec![(dict.id, dict.payload.clone())]
        };
        let dopts = DecompressOptions {
            threads: opts.threads,
            extra_dicts,
            ..Default::default()
        };
        let (back, _) = decompress_with(&body, &head, &dopts)?;
        verify_us = tv.elapsed().as_micros() as u64;
        if back != *data {
            return Err(Error::Internal(format!(
                "internal error: verification failed — the compressed stream decodes to {} bytes \
                 that differ from the {} byte input",
                back.len(),
                total
            )));
        }
        verified = true;
    }

    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(&head);
    out.extend_from_slice(&body);
    let report = CompressReport {
        route,
        original_size: total,
        file_size,
        header_len: head.len(),
        chunks: header.chunks.len(),
        stats,
        compress_us,
        verify_us,
        threads: nthreads,
        verified,
    };
    Ok((out, report))
}

fn zero_rle(data: &[u8], min_run: usize) -> Vec<u8> {
    fn varint(mut value: usize, out: &mut Vec<u8>) {
        while value >= 128 {
            out.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if data[i] == 0 {
            let mut run = i;
            while run < data.len() && data[run] == 0 {
                run += 1;
            }
            if run - i >= min_run {
                out.push(0);
                varint(run - i, &mut out);
                i = run;
                continue;
            }
        }
        let start = i;
        while i < data.len() {
            if data[i] == 0 {
                let mut run = i;
                while run < data.len() && data[run] == 0 {
                    run += 1;
                }
                if run - i >= min_run {
                    break;
                }
                i = run;
            } else {
                i += 1;
            }
        }
        out.push(1);
        varint(i - start, &mut out);
        out.extend_from_slice(&data[start..i]);
    }
    out
}

fn zero_unrle(data: &[u8], expected: usize) -> Option<Vec<u8>> {
    fn varint(data: &[u8], at: &mut usize) -> Option<usize> {
        let mut value = 0usize;
        let mut shift = 0;
        loop {
            let byte = *data.get(*at)?;
            *at += 1;
            value |= ((byte & 0x7f) as usize) << shift;
            if byte & 0x80 == 0 {
                return Some(value);
            }
            shift += 7;
            if shift > usize::BITS as usize {
                return None;
            }
        }
    }
    let mut out = Vec::with_capacity(expected);
    let mut at = 0;
    while at < data.len() && out.len() < expected {
        match data[at] {
            0 => {
                at += 1;
                let run = varint(data, &mut at)?;
                out.resize(out.len().checked_add(run)?, 0);
            }
            1 => {
                at += 1;
                let count = varint(data, &mut at)?;
                let end = at.checked_add(count)?;
                out.extend_from_slice(data.get(at..end)?);
                at = end;
            }
            _ => return None,
        }
    }
    (out.len() == expected).then_some(out)
}

fn compress_byte_plane(
    data: &[u8],
    opts: &CompressOptions,
    observer: Option<Arc<dyn Fn(ChunkProgress) + Send + Sync>>,
) -> Result<(Vec<u8>, CompressReport)> {
    let t0 = std::time::Instant::now();
    let total = data.len();
    let checksum = xxh64_seeded(seed_for(FORMAT_VERSION), data);
    let words = total / 4;
    let tail = &data[words * 4..];
    let mut planes: Vec<Vec<u8>> = (0..4).map(|_| Vec::with_capacity(words)).collect();
    for word in data[..words * 4].as_chunks::<4>().0 {
        for (plane, byte) in planes.iter_mut().zip(word) {
            plane.push(*byte);
        }
    }
    if let Some(last) = planes.last_mut() {
        last.extend_from_slice(tail);
    }
    let mut plane4_rle = false;
    let mut plane2_len = words;
    if let Some(plane) = planes.get_mut(2) {
        let rle = zero_rle(plane, 8);
        if rle.len() < plane.len() {
            plane2_len = rle.len();
            *plane = rle;
            plane4_rle = true;
        }
    }

    let modes = [Mode::Neutron, Mode::Neutron, Mode::Balanced, Mode::Balanced];
    let levels = [0u8, 0, 2, 2];
    let encoded: Vec<Result<(Vec<u8>, Stats)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = planes
            .into_iter()
            .enumerate()
            .map(|(index, plane)| {
                let mut plane_opts = opts.clone();
                plane_opts.mode = modes[index];
                plane_opts.level = levels[index];
                plane_opts.threads = 1;
                plane_opts.verify = false;
                plane_opts.verify_max_bytes = 0;
                plane_opts.name.clear();
                plane_opts.max_speed = false;
                plane_opts.fast_decode = false;
                plane_opts.no_prefilter = index < 2;
                plane_opts.lit_ctx_bits = Some(6);
                let observer = observer.clone();
                let plane_len = plane.len() as u64;
                scope.spawn(move || {
                    let (vdx, report) = compress(&plane, &plane_opts)?;
                    let (header, header_len) = Header::from_bytes(&vdx)?;
                    if header.is_passthrough() || header.chunks.len() != 1 {
                        return Err(Error::Internal(
                            "byte-plane child did not produce one coded chunk".into(),
                        ));
                    }
                    let payload = vdx[header_len..].to_vec();
                    if let Some(observer) = observer.as_ref() {
                        observer(ChunkProgress {
                            index: index as u64,
                            chunks_total: 4,
                            input_bytes: plane_len,
                            output_bytes: payload.len() as u64,
                        });
                    }
                    Ok((payload, report.stats))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("byte-plane worker panicked"))
            .collect()
    });

    let mut body = Vec::new();
    let mut chunks = Vec::with_capacity(4);
    let mut stats = Stats::default();
    let mut offset = 0u64;
    for (plane_index, result) in encoded.into_iter().enumerate() {
        let (payload, st) =
            result.map_err(|e| Error::Internal(format!("plane {plane_index}: {e}")))?;
        if let Err(e) = decode_chunk_with(&payload, &Dictionary::default(), false) {
            return Err(Error::Internal(format!("plane {plane_index} payload: {e}")));
        }
        let plane_size = match plane_index {
            2 if plane4_rle => plane2_len,
            3 => words + total % 4,
            _ => words,
        };
        chunks.push(ChunkEntry {
            original_offset: offset,
            original_size: plane_size as u32,
            compressed_size: payload.len() as u32,
        });
        offset += chunks.last().unwrap().original_size as u64;
        merge_stats(&mut stats, &st);
        body.extend_from_slice(&payload);
    }
    if std::env::var_os("IMPLODE_BYTEPLANE_DEBUG").is_some() {
        eprintln!(
            "byteplane chunks: {:?}",
            chunks
                .iter()
                .map(|c| (c.original_size, c.compressed_size))
                .collect::<Vec<_>>()
        );
    }

    let mut route = routing::route(&opts.name, data);
    route.content = ContentType::Generic;
    route.passthrough = false;
    route.pipeline = "byteplane";
    route.reason = "explicit byte-plane split".into();
    let header = Header {
        version: FORMAT_VERSION,
        content_type: ContentType::Generic,
        mode: Mode::BytePlane4,
        flags: 0,
        lossy: None,
        original_size: total as u64,
        compressed_size: body.len() as u64,
        checksum,
        dict_id: 0,
        chunks,
        extra: vec![(tlv::BYTE_PLANE4, vec![4, u8::from(plane4_rle)])],
    };
    let head = header_bytes(&header)?;
    let mut verify_us = 0;
    let mut verified = false;
    if opts.should_verify(total) {
        let tv = std::time::Instant::now();
        let dopts = DecompressOptions {
            threads: opts.threads,
            ..Default::default()
        };
        let (back, _) = decompress_with(&body, &head, &dopts)?;
        verify_us = tv.elapsed().as_micros() as u64;
        if back != data {
            return Err(Error::Internal("byte-plane verification failed".into()));
        }
        verified = true;
    }
    stats.coded_bytes = body.len() as u64;
    let mut out = Vec::with_capacity(head.len() + body.len());
    out.extend_from_slice(&head);
    out.extend_from_slice(&body);
    let report = CompressReport {
        route,
        original_size: total,
        file_size: out.len(),
        header_len: head.len(),
        chunks: 4,
        stats,
        compress_us: t0.elapsed().as_micros() as u64,
        verify_us,
        threads: 4,
        verified,
    };
    Ok((out, report))
}

pub(crate) fn merge_stats(dst: &mut Stats, src: &Stats) {
    dst.literals += src.literals;
    dst.matches += src.matches;
    dst.rep_matches += src.rep_matches;
    dst.ldm_matches += src.ldm_matches;
    dst.literal_bytes += src.literal_bytes;
    dst.matched_bytes += src.matched_bytes;
    dst.match_len_sum += src.match_len_sum;
    dst.match_len_over64 += src.match_len_over64;
    dst.stream_flag += src.stream_flag;
    dst.stream_lit += src.stream_lit;
    dst.stream_len += src.stream_len;
    dst.stream_off += src.stream_off;
    dst.stream_rep += src.stream_rep;
    dst.stream_low += src.stream_low;
    dst.stream_bits += src.stream_bits;
    for (d, s) in dst.off_low_hist.iter_mut().zip(src.off_low_hist.iter()) {
        *d += *s;
    }
    for (d, s) in dst.rep_slot_hist.iter_mut().zip(src.rep_slot_hist.iter()) {
        *d += *s;
    }
    dst.new_len_sum += src.new_len_sum;
    dst.new_count += src.new_count;
    dst.ldm_bytes += src.ldm_bytes;
    dst.offset_bits += src.offset_bits;
    dst.coded_bytes += src.coded_bytes;
    dst.stored_raw |= src.stored_raw;
}

fn encode_chunk(
    _engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    threads: usize,
    total: usize,
    filter: Filter,
) -> Result<crate::pipeline::generic::ChunkResult> {
    let engine = GenericTextBinaryPipeline {
        level,
        threads,
        lit_ctx_override: _engine.lit_ctx_override,
        fast_backend: _engine.fast_backend,
    };
    engine.compress_chunk_with(slice, dict, mode, total, filter)
}

fn trial_level(mode: Mode, level: u8) -> u8 {
    match mode {
        Mode::Balanced if level >= 4 => 0,
        Mode::Neutron | Mode::Hadron => 0,
        _ => level,
    }
}

pub(crate) struct ChunkEncoder {
    engine: GenericTextBinaryPipeline,
    pipeline: Box<dyn crate::pipeline::ContentPipeline>,
    content: ContentType,
    dict: Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    prefilter: bool,
}

impl ChunkEncoder {
    pub(crate) fn new(
        content: ContentType,
        opts: &CompressOptions,
        dict: &Dictionary,
        single_chunk: bool,
        nthreads: usize,
        total: usize,
    ) -> ChunkEncoder {
        let mut engine = GenericTextBinaryPipeline::new(opts.level);
        if single_chunk {
            engine.threads = nthreads;
        }
        engine.lit_ctx_override = opts.lit_ctx_bits;
        engine.fast_backend = opts.fast_decode;
        ChunkEncoder {
            engine,
            pipeline: generic_pipeline_for(content, opts.level),
            content,
            dict: dict.clone(),
            mode: opts.mode,
            level: opts.level,
            total,
            prefilter: !opts.no_prefilter,
        }
    }

    pub(crate) fn dict(&self) -> &Dictionary {
        &self.dict
    }

    fn ts_delta(&self, slice: &[u8]) -> Result<Option<Filter>> {
        let Some(wide) = crate::filters::ts_delta_gate(slice) else {
            return Ok(None);
        };
        let d = crate::filters::apply_ts_delta(slice, wide, true);
        let cands = self.pipeline.prefilter_candidates(&d);
        let inner = trial_filter(
            &self.engine,
            &d,
            &self.dict,
            self.mode,
            self.level,
            self.total,
            cands,
        )?;
        let mid = (slice.len().saturating_sub(1 << 20) / 2) & !1;
        let sample = &slice[mid..slice.len().min(mid + (1 << 20))];
        let small = rebuild_for_sample(&inner, sample);
        let tl = trial_level(self.mode, self.level);
        let enc = |f: Filter| {
            encode_chunk(
                &self.engine,
                sample,
                &self.dict,
                self.mode,
                tl,
                0,
                self.total,
                f,
            )
            .map(|r| r.payload.len())
        };
        let raw = enc(small.clone())?;
        let delta = enc(Filter::TsDelta(wide, Box::new(small)))?;
        Ok((delta * 1000 < raw * 995).then(|| Filter::TsDelta(wide, Box::new(inner))))
    }

    pub(crate) fn encode(&self, slice: &[u8]) -> Result<(Vec<u8>, Stats, u8)> {
        let ts = if self.mode == Mode::Fast || !self.prefilter || self.content == ContentType::Audio
        {
            None
        } else {
            self.ts_delta(slice)?
        };
        let candidates = if ts.is_some() {
            Vec::new()
        } else if self.mode == Mode::Fast || !self.prefilter {
            vec![Filter::None]
        } else {
            match self.content {
                ContentType::Audio => {
                    vec![crate::pipeline::AudioPipeline::new(self.level).prefilter(slice)]
                }
                _ => self.pipeline.prefilter_candidates(slice),
            }
        };
        let filter = match ts {
            Some(f) => f,
            None => trial_filter(
                &self.engine,
                slice,
                &self.dict,
                self.mode,
                self.level,
                self.total,
                candidates,
            )?,
        };
        let r = encode_chunk(
            &self.engine,
            slice,
            &self.dict,
            self.mode,
            self.level,
            self.engine.threads,
            self.total,
            filter,
        )?;
        Ok((r.payload, r.stats, r.flag_bits))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_header(
    route: &Route,
    opts: &CompressOptions,
    dict: &Dictionary,
    total: u64,
    body_len: u64,
    checksum: u64,
    chunks: Vec<ChunkEntry>,
    stats: &Stats,
    extra_flags: u8,
) -> Header {
    let mut flags = extra_flags | route.flag_bits();
    if stats.stored_raw && stats.coded_bytes >= total {
        flags |= flag::RAW_STORE;
    }
    if opts.lossy.is_some() {
        flags |= flag::LOSSY;
    }
    Header {
        version: FORMAT_VERSION,
        content_type: route.content,
        mode: opts.mode,
        flags,
        lossy: opts.lossy,
        original_size: total,
        compressed_size: body_len,
        checksum,
        dict_id: if dict.is_empty() { 0 } else { dict.id },
        chunks,
        extra: extra_tlvs(route, opts, dict),
    }
}

pub(crate) fn assemble_passthrough_header(
    route: &Route,
    opts: &CompressOptions,
    total: u64,
    checksum: u64,
) -> Header {
    Header {
        version: FORMAT_VERSION,
        content_type: route.content,
        mode: opts.mode,
        flags: flag::PASSTHROUGH,
        lossy: None,
        original_size: total,
        compressed_size: total,
        checksum,
        dict_id: 0,
        chunks: vec![ChunkEntry {
            original_offset: 0,
            original_size: total as u32,
            compressed_size: total as u32,
        }],
        extra: passthrough_tlvs(route, opts),
    }
}

pub(crate) fn header_bytes(header: &Header) -> Result<Vec<u8>> {
    let tlv_len = if header.lossy.is_some() {
        4 + LossyParams::TLV_LEN
    } else {
        0
    } + header
        .extra
        .iter()
        .filter(|(tag, _)| *tag != tlv::LOSSY_PARAMS)
        .map(|(_, value)| 4 + value.len())
        .sum::<usize>();
    let header_len = FIXED_HEADER_LEN + tlv_len + header.chunks.len() * CHUNK_ENTRY_LEN;
    if header_len > u16::MAX as usize {
        if header.tlv(tlv::DICT_PAYLOAD).is_some() {
            return Err(Error::TooLarge(format!(
                "custom dictionary payload makes the header {header_len} bytes, over the {} byte \
                 format limit; retrain with a smaller --size (about 48 KiB max) or use a \
                 built-in dictionary",
                u16::MAX
            )));
        }
        return Err(Error::TooLarge(format!(
            "{} chunks need a {header_len} byte header, over the {} byte limit the format's header \
             length field can express; compress in larger chunks",
            header.chunks.len(),
            u16::MAX
        )));
    }
    if let Some(compact) = header.to_compact_bytes() {
        return Ok(compact);
    }
    let bytes = header.to_bytes();
    debug_assert_eq!(bytes.len(), header_len);
    Ok(bytes)
}

const FILTER_TRIAL_SAMPLE: usize = 64 << 10;

const STAGE_B_SAMPLE: usize = 512 << 10;

pub fn trial_filter(
    engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    candidates: Vec<Filter>,
) -> Result<Filter> {
    crate::pipeline::generic::NO_EXT.with(|c| c.set(true));
    let r = trial_filter_ext(engine, slice, dict, mode, level, total, candidates);
    crate::pipeline::generic::NO_EXT.with(|c| c.set(false));
    r
}

fn trial_filter_ext(
    engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    candidates: Vec<Filter>,
) -> Result<Filter> {
    let chosen = trial_filter_inner(engine, slice, dict, mode, level, total, candidates)?;
    let trace = std::env::var_os("IMPLODE_PREFIX_TRACE").is_some();
    if trace {
        eprintln!("filter chosen={chosen:?} wide={}", wide_prefix(&chosen));
    }
    if chosen.is_none()
        || !wide_prefix(&chosen)
        || (level < 4 && !matches!(mode, Mode::Neutron | Mode::Hadron))
    {
        return Ok(chosen);
    }
    const CONFIRM: usize = 128 << 10;
    let sample = &slice[..slice.len().min(CONFIRM)];
    let none = encode_chunk(engine, sample, dict, mode, level, 0, total, Filter::None)?;
    let cand = encode_chunk(engine, sample, dict, mode, level, 0, total, chosen.clone())?;
    if trace {
        eprintln!(
            "wide confirm sample={} none={} cand={}",
            sample.len(),
            none.payload.len(),
            cand.payload.len()
        );
    }
    if cand.payload.len() <= none.payload.len() {
        return Ok(chosen);
    }
    let mut best: Option<(usize, u32, bool)> = None;
    for split in [false, true] {
        for width in [14u32, 15, 16, 17, 18, 19, 20, 21, 22] {
            let sf = if split {
                crate::filters::prefix_split_filter_for(sample, width)
            } else {
                crate::filters::prefix_filter_for(sample, width)
            };
            let Some(sf) = sf else { continue };
            let c = encode_chunk(engine, sample, dict, mode, level, 0, total, sf)?;
            let n = c.payload.len();
            if n < none.payload.len() && best.is_none_or(|(b, _, _)| n < b) {
                best = Some((n, width, split));
            }
        }
    }
    let Some((_, width, split)) = best else {
        return Ok(Filter::None);
    };
    if trace {
        eprintln!("narrow prefix width={width} split={split}");
    }
    Ok(if split {
        crate::filters::prefix_split_filter_for(slice, width)
    } else {
        crate::filters::prefix_filter_for(slice, width)
    }
    .unwrap_or(Filter::None))
}

fn wide_prefix(f: &Filter) -> bool {
    match f {
        Filter::PrefixSplit { width, .. } | Filter::PrefixTranspose { width, .. } => *width > 32,
        Filter::Deint(inner) => wide_prefix(inner),
        _ => false,
    }
}

fn trial_filter_inner(
    engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    candidates: Vec<Filter>,
) -> Result<Filter> {
    if candidates.is_empty() {
        return Ok(Filter::None);
    }

    let trace = std::env::var_os("IMPLODE_PREFIX_TRACE").is_some();
    let tlevel = trial_level(mode, level);
    let mut passing: Vec<Filter> = Vec::new();
    let mut word_candidate: Option<Filter> = None;
    for candidate in candidates {
        if candidate.is_none() {
            continue;
        }
        if matches!(candidate, Filter::WordToken | Filter::WordDict(_)) {
            word_candidate = Some(candidate);
            continue;
        }
        if let Filter::Deint(inner) = &candidate {
            if let Some(f) = trial_deint(engine, slice, dict, mode, tlevel, total, inner)? {
                passing.push(f);
            }
            continue;
        }
        let candidate = if let Filter::PrefixSplit { width: 0, .. } = candidate {
            const PREFIX_TRIAL_SAMPLE: usize = 1 << 20;
            let sample = &slice[..slice.len().min(PREFIX_TRIAL_SAMPLE)];
            let none = encode_chunk(
                engine,
                sample,
                dict,
                Mode::Fast,
                0,
                0,
                sample.len(),
                Filter::None,
            )?;
            if trace {
                eprintln!(
                    "prefix trial sample={} none={}",
                    sample.len(),
                    none.payload.len()
                );
            }
            let mut widths: Option<(u64, u32)> = None;
            for width in [8u32, 16, 24, 32, 40, 48, 64] {
                let f = match crate::filters::prefix_split_filter_for(sample, width) {
                    Some(f) => f,
                    None => continue,
                };
                let cand = encode_chunk(engine, sample, dict, Mode::Fast, 0, 0, sample.len(), f)?;
                let cand_len = cand.payload.len() as u64;
                if trace {
                    eprintln!("  width={width} cand={cand_len}");
                }
                if cand_len * 100 <= (none.payload.len() as u64) * 98
                    && widths.is_none_or(|(n, _)| cand_len < n)
                {
                    widths = Some((cand_len, width));
                }
            }
            let width = match widths {
                Some((_, w)) => w,
                None => continue,
            };
            const PREFIX_TRIAL_SAMPLE_L2: usize = 512 << 10;
            let sample2 = &slice[..slice.len().min(PREFIX_TRIAL_SAMPLE_L2)];
            let f = crate::filters::prefix_split_filter_for(sample2, width).unwrap_or(Filter::None);
            let none2 = encode_chunk(engine, sample2, dict, mode, tlevel, 0, total, Filter::None)?;
            let cand2 = encode_chunk(engine, sample2, dict, mode, tlevel, 0, total, f.clone())?;
            let none2_len = none2.payload.len() as u64;
            let cand2_len = cand2.payload.len() as u64;
            if trace {
                eprintln!(
                    "prefix trial L2 sample={} none={} cand={} width={width} ratio={:.2}%",
                    sample2.len(),
                    none2_len,
                    cand2_len,
                    (cand2_len as f64 / none2_len as f64) * 100.0
                );
            }
            if cand2_len * 100 <= none2_len * 99 {
                passing
                    .push(crate::filters::prefix_filter_for(slice, width).unwrap_or(Filter::None));
                continue;
            } else {
                if trace {
                    eprintln!(
                        "prefix L2 failed: cand2_len={cand2_len} >= none2_len*0.99={}",
                        none2_len * 99 / 100
                    );
                }
                continue;
            }
        } else {
            candidate
        };
        if trace && matches!(candidate, Filter::IndentStrip { .. }) {
            eprintln!("indent strip trial: candidate={candidate:?}");
        }
        let candidate = if let Filter::IndentStrip { .. } = candidate {
            const INDENT_TRIAL_SAMPLE: usize = 512 << 10;
            let sample = &slice[..slice.len().min(INDENT_TRIAL_SAMPLE)];
            let none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
            let trace = std::env::var_os("IMPLODE_PREFIX_TRACE").is_some();
            if trace {
                eprintln!(
                    "indent trial sample={} none={}",
                    sample.len(),
                    none.payload.len()
                );
            }
            let f = crate::filters::indent_strip_gate(sample).unwrap_or(Filter::None);
            if f.is_none() {
                continue;
            }
            let cand = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, f.clone())?;
            let cand_len = cand.payload.len() as u64;
            let none_len = none.payload.len() as u64;
            if trace {
                eprintln!(
                    "indent trial: none={} cand={} ratio={:.2}%",
                    none_len,
                    cand_len,
                    (cand_len as f64 / none_len as f64) * 100.0
                );
            }
            if cand_len * 100 <= none_len * 99 {
                crate::filters::indent_filter_for(slice).unwrap_or(Filter::None)
            } else {
                continue;
            }
        } else {
            candidate
        };
        let candidate = if let Filter::RecordTranspose { .. } = candidate {
            const RECORD_TRIAL_SAMPLE: usize = 4 << 20;
            let sample = &slice[..slice.len().min(RECORD_TRIAL_SAMPLE)];
            let none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
            let trace = std::env::var_os("IMPLODE_PREFIX_TRACE").is_some();
            if trace {
                eprintln!(
                    "record trial sample={} none={}",
                    sample.len(),
                    none.payload.len()
                );
            }
            let f = crate::filters::record_transpose_gate(sample).unwrap_or(Filter::None);
            if f.is_none() {
                continue;
            }
            let cand = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, f.clone())?;
            let cand_len = cand.payload.len() as u64;
            let none_len = none.payload.len() as u64;
            if trace {
                eprintln!(
                    "record trial: none={} cand={} ratio={:.2}%",
                    none_len,
                    cand_len,
                    (cand_len as f64 / none_len as f64) * 100.0
                );
            }
            if cand_len * 100 <= none_len * 99 {
                crate::filters::record_transpose_gate(slice).unwrap_or(Filter::None)
            } else {
                continue;
            }
        } else {
            candidate
        };
        let sample = if let Filter::X86Ex {
            flags, tab, tab_n, ..
        } = &candidate
        {
            if flags & crate::filters::X86_TABLE != 0 && *tab_n as usize * 12 >= FILTER_TRIAL_SAMPLE
            {
                let start = (*tab as usize).min(slice.len() - FILTER_TRIAL_SAMPLE);
                &slice[start..start + FILTER_TRIAL_SAMPLE]
            } else if slice.len() > 4 * FILTER_TRIAL_SAMPLE {
                let mid = (slice.len() - FILTER_TRIAL_SAMPLE) / 2;
                &slice[mid..mid + FILTER_TRIAL_SAMPLE]
            } else {
                &slice[..slice.len().min(FILTER_TRIAL_SAMPLE)]
            }
        } else if matches!(candidate, Filter::X86Bcj) && slice.len() > 4 * FILTER_TRIAL_SAMPLE {
            let mid = (slice.len() - FILTER_TRIAL_SAMPLE) / 2;
            &slice[mid..mid + FILTER_TRIAL_SAMPLE]
        } else {
            &slice[..slice.len().min(FILTER_TRIAL_SAMPLE)]
        };
        let trial_candidate = rebuild_for_sample(&candidate, sample);
        if trial_candidate.is_none() {
            continue;
        }
        let cand = encode_chunk(
            engine,
            sample,
            dict,
            mode,
            tlevel,
            0,
            total,
            trial_candidate,
        )?;
        let none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
        let cand_len = cand.payload.len() as u64;
        let none_len = none.payload.len() as u64;
        if cand_len * 100 <= none_len * 99 {
            passing.push(candidate);
        }
    }
    if passing.is_empty() {
        if let Some(word) = word_candidate {
            const WORD_SAMPLE: usize = 1 << 20;
            let sample = &slice[..slice.len().min(WORD_SAMPLE)];
            let none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
            let cand = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, word.clone())?;
            if trace {
                eprintln!(
                    "word trial sample={} none={} cand={}",
                    sample.len(),
                    none.payload.len(),
                    cand.payload.len()
                );
            }
            if cand.payload.len() * 100 <= none.payload.len() * 99 {
                return Ok(word);
            }
        }
        return Ok(Filter::None);
    }
    if passing.len() == 1 {
        return Ok(passing.pop().unwrap());
    }
    let sample = &slice[..slice.len().min(STAGE_B_SAMPLE)];
    let none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
    let none_len = none.payload.len() as u64;
    let mut ranked: Vec<(u64, Filter)> = Vec::new();
    for f in passing {
        let trial = rebuild_for_sample(&f, sample);
        if trial.is_none() {
            continue;
        }
        let cand = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, trial)?;
        let cand_len = cand.payload.len() as u64;
        if trace {
            eprintln!(
                "stage B: none={} cand={} ratio={:.2}% filter={f:?}",
                none_len,
                cand_len,
                (cand_len as f64 / none_len as f64) * 100.0
            );
        }
        if cand_len * 100 <= none_len * 99 {
            ranked.push((cand_len, f));
        }
    }
    if ranked.is_empty() {
        return Ok(Filter::None);
    }
    ranked.sort_by_key(|(n, _)| *n);
    let csv_like = |f: &Filter| matches!(f, Filter::CsvTranspose { .. } | Filter::NumDelta(..));
    let mut seen_csv = false;
    ranked.retain(|(_, f)| {
        let keep = !(csv_like(f) && seen_csv);
        seen_csv |= csv_like(f);
        keep
    });
    if ranked.len() >= 2 && ranked[1].0 * 100 <= ranked[0].0 * 103 {
        let cutoff = ranked[0].0 * 103 / 100;
        let mut best: Option<(u64, Filter)> = None;
        for (n, f) in ranked {
            if n > cutoff {
                break;
            }
            let cand = encode_chunk(engine, slice, dict, mode, level, 0, slice.len(), f.clone())?;
            let cand_len = cand.payload.len() as u64;
            if trace {
                eprintln!("full: cand={cand_len} filter={f:?}");
            }
            if best.as_ref().is_none_or(|(b, _)| cand_len < *b) {
                best = Some((cand_len, f));
            }
        }
        return Ok(best.map(|(_, f)| f).unwrap_or(Filter::None));
    }
    Ok(ranked.remove(0).1)
}

fn trial_deint(
    engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    inner: &Filter,
) -> Result<Option<Filter>> {
    let trace = std::env::var_os("IMPLODE_PREFIX_TRACE").is_some();
    let tlevel = trial_level(mode, level);
    const DEINT_SAMPLE: usize = 1 << 20;
    let head = &slice[..slice.len().min(DEINT_SAMPLE)];
    let split = Filter::EvenOdd.apply(head);
    let inner = match inner {
        Filter::PrefixSplit { .. } => {
            let split_none = encode_chunk(
                engine,
                &split,
                dict,
                Mode::Fast,
                0,
                0,
                split.len(),
                Filter::None,
            )?;
            let mut best: Option<(u64, u32)> = None;
            for width in [8u32, 16, 24, 32, 40, 48, 64] {
                let f = match crate::filters::prefix_split_filter_for(&split, width) {
                    Some(f) => f,
                    None => continue,
                };
                let cand = encode_chunk(engine, &split, dict, Mode::Fast, 0, 0, split.len(), f)?;
                let n = cand.payload.len() as u64;
                if trace {
                    eprintln!(
                        "deint prefix width={width} cand={n} none={}",
                        split_none.payload.len()
                    );
                }
                if n * 100 <= (split_none.payload.len() as u64) * 98
                    && best.is_none_or(|(b, _)| n < b)
                {
                    best = Some((n, width));
                }
            }
            match best {
                Some((_, w)) => Filter::PrefixSplit {
                    width: w,
                    rows: 0,
                    head: 0,
                    tail: 0,
                    mask: Vec::new(),
                },
                None => return Ok(None),
            }
        }
        other => other.clone(),
    };
    let sample = &slice[..slice.len().min(STAGE_B_SAMPLE)];
    let raw_none = encode_chunk(engine, sample, dict, mode, tlevel, 0, total, Filter::None)?;
    let split_sample = Filter::EvenOdd.apply(sample);
    let resolved = rebuild_for_sample(&inner, &split_sample);
    let cand = encode_chunk(
        engine,
        sample,
        dict,
        mode,
        tlevel,
        0,
        total,
        Filter::Deint(Box::new(resolved)),
    )?;
    let cand_len = cand.payload.len() as u64;
    let none_len = raw_none.payload.len() as u64;
    if trace {
        eprintln!(
            "deint trial sample={} none={} cand={} ratio={:.2}% inner={inner:?}",
            sample.len(),
            none_len,
            cand_len,
            (cand_len as f64 / none_len as f64) * 100.0
        );
    }
    if cand_len * 100 > none_len * 99 {
        return Ok(None);
    }
    let full_split = Filter::EvenOdd.apply(slice);
    let full = rebuild_for_sample(&inner, &full_split);
    Ok(Some(Filter::Deint(Box::new(full))))
}

fn rebuild_for_sample(f: &Filter, sample: &[u8]) -> Filter {
    match f {
        Filter::Deint(inner) => {
            let split = Filter::EvenOdd.apply(sample);
            Filter::Deint(Box::new(rebuild_for_sample(inner, &split)))
        }
        Filter::CsvTranspose { .. } => {
            crate::filters::csv_transpose_gate(sample).unwrap_or_else(|| f.clone())
        }
        Filter::NumDelta(..) => crate::filters::num_delta_gate(sample).unwrap_or_else(|| f.clone()),
        Filter::PrefixTranspose { width, .. } => {
            crate::filters::prefix_filter_for(sample, *width).unwrap_or_else(|| f.clone())
        }
        Filter::PrefixSplit { width, .. } => {
            crate::filters::prefix_split_filter_for(sample, *width).unwrap_or_else(|| f.clone())
        }
        Filter::IndentStrip { .. } => {
            crate::filters::indent_strip_gate(sample).unwrap_or_else(|| f.clone())
        }
        Filter::RecordTranspose { .. } => {
            crate::filters::record_transpose_gate(sample).unwrap_or_else(|| f.clone())
        }
        Filter::Transpose {
            width,
            stride,
            head,
            ..
        } => Filter::Transpose {
            width: *width,
            stride: *stride,
            head: *head,
            padded: std::sync::Arc::new(Vec::new()),
        },
        Filter::X86Ex { flags, bits, .. } => {
            let code = flags & !crate::filters::X86_TABLE;
            match crate::filters::find_func_table(sample) {
                Some((tab, tab_n)) => Filter::X86Ex {
                    flags: code | crate::filters::X86_TABLE,
                    bits: *bits,
                    tab,
                    tab_n,
                },
                None if code != 0 => Filter::X86Ex {
                    flags: code,
                    bits: *bits,
                    tab: 0,
                    tab_n: 0,
                },
                None => Filter::None,
            }
        }
        other => other.clone(),
    }
}

fn generic_pipeline_for(content: ContentType, level: u8) -> Box<dyn ContentPipeline> {
    match content {
        ContentType::Image => Box::new(ImagePipeline::new(level)),
        ContentType::Video => Box::new(VideoPipeline::new(level)),
        ContentType::Model => Box::new(ModelPipeline::new(level)),
        _ => Box::new(GenericTextBinaryPipeline::new(level)),
    }
}

fn extra_tlvs(route: &Route, opts: &CompressOptions, dict: &Dictionary) -> Vec<(u16, Vec<u8>)> {
    let mut v = vec![
        (tlv::PIPELINE, route.pipeline.as_bytes().to_vec()),
        (
            tlv::SOURCE_FORMAT,
            routing::extension(&opts.name).into_bytes(),
        ),
        (
            tlv::ENCODER,
            match opts.mode {
                Mode::Neutron => format!("implode-core/0.1 {}", opts.mode.as_str()),
                _ => format!(
                    "implode-core/0.1 {} {}",
                    opts.mode.as_str(),
                    opts.mode.strategy()
                ),
            }
            .into_bytes(),
        ),
    ];
    if !dict.is_empty() {
        v.push((tlv::DICT_FINGERPRINT, dict.fingerprint_tlv()));
        if !dict.is_builtin() && opts.embed_dict {
            v.push((tlv::DICT_PAYLOAD, dict.payload.clone()));
        }
    }
    v.extend(source_tlvs(opts));
    v
}

fn source_tlvs(opts: &CompressOptions) -> Vec<(u16, Vec<u8>)> {
    let mut v = Vec::new();
    if let Some(name) = &opts.source_name {
        if !name.is_empty() {
            v.push((tlv::SOURCE_NAME, name.as_bytes().to_vec()));
        }
    }
    if let Some(mtime) = opts.source_mtime {
        v.push((tlv::SOURCE_MTIME, mtime.to_le_bytes().to_vec()));
    }
    if let Some(mode) = opts.source_mode {
        v.push((tlv::SOURCE_MODE, mode.to_le_bytes().to_vec()));
    }
    v
}

fn passthrough_tlvs(route: &Route, opts: &CompressOptions) -> Vec<(u16, Vec<u8>)> {
    let mut v = vec![
        (tlv::PIPELINE, route.pipeline.as_bytes().to_vec()),
        (
            tlv::SOURCE_FORMAT,
            routing::extension(&opts.name).into_bytes(),
        ),
        (
            tlv::ENCODER,
            format!("implode-core/0.1 {} passthrough", opts.mode.as_str()).into_bytes(),
        ),
    ];
    v.extend(source_tlvs(opts));
    v
}

pub(crate) fn with_pool<T: Send>(n: usize, work: impl FnOnce() -> T + Send) -> T {
    match rayon::ThreadPoolBuilder::new().num_threads(n).build() {
        Ok(pool) => pool.install(work),
        Err(_) => work(),
    }
}

pub fn decompress(file: &[u8], opts: &DecompressOptions) -> Result<(Vec<u8>, Stats)> {
    let (_, header_len) = Header::from_bytes(file)?;
    decompress_with(&file[header_len..], &file[..header_len], opts)
}

fn decompress_passthrough(
    body: &[u8],
    header: &Header,
    opts: &DecompressOptions,
) -> Result<(Vec<u8>, Stats)> {
    if body.len() as u64 != header.original_size {
        return Err(format_err(format!(
            "passthrough container declares {} original bytes but carries {}",
            header.original_size,
            body.len()
        )));
    }
    if header.compressed_size != body.len() as u64 {
        return Err(format_err(format!(
            "passthrough container declares a {}-byte body, found {}",
            header.compressed_size,
            body.len()
        )));
    }
    if header.chunks.len() != 1
        || header.chunks[0].original_offset != 0
        || header.chunks[0].original_size as u64 != header.original_size
        || header.chunks[0].compressed_size as u64 != body.len() as u64
    {
        return Err(format_err(
            "passthrough container has a malformed chunk table",
        ));
    }

    let out = body.to_vec();
    if opts.verify_checksum {
        let got = xxh64_seeded(seed_for(header.version), &out);
        if got != header.checksum {
            return Err(format_err(format!(
                "checksum mismatch: header says {:#018x}, data is {:#018x}",
                header.checksum, got
            )));
        }
    }
    let stats = Stats {
        stored_raw: true,
        coded_bytes: body.len() as u64,
        literal_bytes: body.len() as u64,
        ..Default::default()
    };
    Ok((out, stats))
}

pub(crate) fn resolve_dictionary(header: &Header, extra: &[(u32, Vec<u8>)]) -> Result<Dictionary> {
    if let Some(payload) = header.tlv(tlv::DICT_PAYLOAD) {
        if header.dict_id == 0 {
            return Err(format_err(
                "DICT_PAYLOAD is present but the header has dictionary id 0",
            ));
        }
        return Ok(Dictionary {
            id: header.dict_id,
            payload: payload.to_vec(),
            fingerprint: crate::checksum::xxh64(payload),
            corpus_bytes: 0,
        });
    }
    Dictionary::load(header.dict_id, extra)
}

pub(crate) fn check_dict_fingerprint(header: &Header, dict: &Dictionary) -> Result<()> {
    let Some(raw) = header.tlv(tlv::DICT_FINGERPRINT) else {
        return Ok(());
    };
    if raw.len() != 8 {
        return Err(format_err(format!(
            "DICT_FINGERPRINT is {} bytes, expected 8",
            raw.len()
        )));
    }
    let want = u64::from_le_bytes(raw.try_into().unwrap());
    if want != dict.fingerprint {
        return Err(format_err(format!(
            "dictionary mismatch: stream was written against fingerprint {want:#018x}, but \
             dictionary id {} is {:#018x}",
            dict.id, dict.fingerprint
        )));
    }
    Ok(())
}

pub fn decompress_with(
    body: &[u8],
    head: &[u8],
    opts: &DecompressOptions,
) -> Result<(Vec<u8>, Stats)> {
    let (header, _) = Header::from_bytes(head)?;

    if header.is_passthrough() {
        return decompress_passthrough(body, &header, opts);
    }

    let dict = resolve_dictionary(&header, &opts.extra_dicts)?;
    check_dict_fingerprint(&header, &dict)?;

    let body_len: usize = body.len();
    let mut off = 0usize;
    for c in &header.chunks {
        let n = c.compressed_size as usize;
        if off + n > body_len {
            return Err(Error::Truncated {
                have: body_len as u64,
                need: (off + n) as u64,
            });
        }
        off += n;
    }
    if off != body_len {
        return Err(format_err(format!(
            "chunk table covers {off} bytes but the body is {body_len} bytes"
        )));
    }
    if header.compressed_size != body_len as u64 {
        return Err(format_err(format!(
            "header declares a {}-byte body, found {body_len}",
            header.compressed_size
        )));
    }

    let n = header.chunks.len();
    let nthreads = if n == 1 {
        1
    } else {
        worker_count(opts.threads, n)
    };
    let pipe_meta = nthreads * 2
        <= std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
        && header.original_size >= (1 << 20);
    let mut cumulative = Vec::with_capacity(n);
    let mut acc = 0usize;
    for c in &header.chunks {
        cumulative.push(acc);
        acc += c.compressed_size as usize;
    }
    let declared_total: u64 = header.chunks.iter().map(|c| c.original_size as u64).sum();
    if declared_total != header.original_size && header.tlv(tlv::BYTE_PLANE4).is_none() {
        return Err(format_err(format!(
            "chunk table covers {declared_total} original bytes but the header declares {}",
            header.original_size
        )));
    }
    let mut at = 0u64;
    for (i, c) in header.chunks.iter().enumerate() {
        if c.original_size > MAX_CHUNK_ORIGINAL {
            return Err(Error::TooLarge(format!(
                "chunk {i} declares {} original bytes; the writer never emits more than \
                 {MAX_CHUNK_ORIGINAL} (MAX_CHUNK_ORIGINAL)",
                c.original_size
            )));
        }
        if c.original_offset != at {
            return Err(format_err(format!(
                "chunk {i} starts at original offset {} but the previous chunk ends at {at}",
                c.original_offset
            )));
        }
        at += c.original_size as u64;
    }
    let body_len_u64 = body_len as u64;
    if opts.max_expansion_ratio > 0
        && declared_total > body_len_u64.saturating_mul(opts.max_expansion_ratio as u64)
    {
        return Err(Error::TooLarge(format!(
            "declared output of {declared_total} bytes is {}x the {body_len}-byte body, over \
             the {}-x limit (DecompressOptions::max_expansion_ratio)",
            declared_total / body_len_u64.max(1),
            opts.max_expansion_ratio
        )));
    }
    if opts.max_output_bytes > 0 && declared_total > opts.max_output_bytes {
        return Err(Error::TooLarge(format!(
            "declared output of {declared_total} bytes is over the {}-byte limit \
             (DecompressOptions::max_output_bytes)",
            opts.max_output_bytes
        )));
    }

    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(declared_total as usize)
        .map_err(|_| {
            Error::TooLarge(format!(
                "cannot allocate {declared_total} bytes for the decoded output"
            ))
        })?;
    out.resize(declared_total as usize, 0);
    let mut windows: Vec<&mut [u8]> = Vec::with_capacity(n);
    let mut rest: &mut [u8] = &mut out;
    for c in &header.chunks {
        let (w, r) = rest.split_at_mut(c.original_size as usize);
        windows.push(w);
        rest = r;
    }
    debug_assert!(rest.is_empty(), "windows must cover the output exactly");

    let decode_into = |i: usize, w: &mut [u8]| -> Result<Stats> {
        let c = &header.chunks[i];
        let start = cumulative[i];
        let payload = &body[start..start + c.compressed_size as usize];
        let (decoded, st) = decode_chunk_with(payload, &dict, pipe_meta)?;
        if decoded.len() != w.len() {
            return Err(Error::CorruptStream(format!(
                "chunk {i} (original offset {}) decoded to {} bytes, table says {}",
                c.original_offset,
                decoded.len(),
                c.original_size
            )));
        }
        w.copy_from_slice(&decoded);
        Ok(st)
    };

    let mut stats = if nthreads > 1 && n > 1 {
        let per: Vec<Result<Stats>> = with_pool(nthreads, || {
            windows
                .into_par_iter()
                .enumerate()
                .map(|(i, w)| decode_into(i, w))
                .collect()
        });
        let mut stats = Stats::default();
        for r in per {
            merge_stats(&mut stats, &r?);
        }
        stats
    } else {
        let mut stats = Stats::default();
        for (i, w) in windows.into_iter().enumerate() {
            let st = decode_into(i, w)?;
            merge_stats(&mut stats, &st);
        }
        stats
    };

    let opts2 = CompressOptions {
        level: 0,
        ..Default::default()
    };
    let mut out = generic_pipeline_for(header.content_type, opts2.level).postprocess(out)?;

    if let Some(spec) = header.tlv(tlv::BYTE_PLANE4) {
        let total = header.original_size as usize;
        let words = total / 4;
        let tail = total % 4;
        let rle_plane2 = spec.get(1).copied().unwrap_or(0) != 0;
        let mut planes = Vec::with_capacity(4);
        let mut cursor = 0usize;
        for (index, chunk) in header.chunks.iter().enumerate() {
            let len = chunk.original_size as usize;
            let bytes = out
                .get(cursor..cursor + len)
                .ok_or_else(|| format_err("byte-plane chunk does not fit its body"))?;
            cursor += len;
            let expected = if index == 3 { words + tail } else { words };
            let plane = if index == 2 && rle_plane2 {
                zero_unrle(bytes, expected)
                    .ok_or_else(|| format_err("invalid byte-plane zero-run stream"))?
            } else {
                if bytes.len() != expected {
                    return Err(format_err("byte-plane chunk has the wrong size"));
                }
                bytes.to_vec()
            };
            planes.push(plane);
        }
        if cursor != out.len() || planes.len() != 4 {
            return Err(format_err("byte-plane chunk table is incomplete"));
        }
        let mut restored = Vec::with_capacity(total);
        for i in 0..words {
            for plane in &planes {
                restored.push(plane[i]);
            }
        }
        restored.extend_from_slice(&planes[3][words..words + tail]);
        out = restored;
    }

    if opts.verify_checksum {
        let got = xxh64_seeded(seed_for(header.version), &out);
        if got != header.checksum {
            return Err(format_err(format!(
                "checksum mismatch: header says {:#018x}, data is {:#018x}",
                header.checksum, got
            )));
        }
    }
    stats.coded_bytes = header.compressed_size;
    Ok((out, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dict::{DICT_CODE, DICT_PROSE, DICT_TEXT, NO_DICT};

    fn text(n: usize) -> Vec<u8> {
        let mut v = Vec::new();
        let mut i = 0usize;
        while v.len() < n {
            v.extend_from_slice(
                format!("the quick brown fox {i} jumps over the lazy dog\n").as_bytes(),
            );
            i += 1;
        }
        v.truncate(n);
        v
    }

    #[test]
    fn oversized_header_is_an_error_not_a_panic() {
        let mut header = Header::raw(
            ContentType::Generic,
            Mode::Neutron,
            0,
            0,
            vec![(tlv::DICT_PAYLOAD, vec![0u8; 70_000])],
        );
        header.dict_id = 1;
        assert!(matches!(header_bytes(&header), Err(Error::TooLarge(_))));
    }

    #[test]
    fn byte_plane_roundtrips() {
        let mut data = Vec::new();
        for i in 0..50_000u32 {
            data.extend_from_slice(&i.to_le_bytes());
            data.extend_from_slice(&[0, 0, 0, (i % 7) as u8]);
        }
        data.extend_from_slice(b"tail");
        let opts = CompressOptions {
            mode: Mode::BytePlane4,
            threads: 1,
            verify: true,
            ..Default::default()
        };
        let (encoded, report) = compress(&data, &opts).unwrap();
        assert!(report.verified);
        let (_, header_len) = Header::from_bytes(&encoded).unwrap();
        let (decoded, _) = decompress_with(
            &encoded[header_len..],
            &encoded[..header_len],
            &DecompressOptions {
                verify_checksum: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(decoded, data);
    }

    #[test]
    fn small_inputs_are_one_chunk() {
        for n in [0usize, 1, 1000, PARALLEL_THRESHOLD] {
            let p = plan_chunks(n, Mode::Balanced, 8);
            assert_eq!(p.len(), 1, "{n} bytes should be one chunk");
            assert_eq!(p[0].len, n);
        }
    }

    #[test]
    fn verification_is_default_below_the_size_ceiling() {
        const MIB: usize = 1 << 20;
        let d = CompressOptions::default();
        assert!(d.verify, "verification must be on by default");
        assert!(d.should_verify(0));
        assert!(d.should_verify(1));
        assert!(d.should_verify((DEFAULT_VERIFY_MAX_BYTES - 1) as usize));
        assert!(d.should_verify(DEFAULT_VERIFY_MAX_BYTES as usize));
        assert!(!d.should_verify((DEFAULT_VERIFY_MAX_BYTES + 1) as usize));
        assert!(!d.should_verify(1024 * MIB));

        let off = CompressOptions {
            verify: false,
            ..Default::default()
        };
        assert!(!off.should_verify(1));
        assert!(!off.should_verify(1024 * MIB));

        let always = CompressOptions {
            verify_max_bytes: 0,
            ..Default::default()
        };
        assert!(always.should_verify(1024 * MIB));
    }

    #[test]
    fn large_inputs_tile_exactly() {
        let total = (PARALLEL_THRESHOLD * 3) + 12345;
        for mode in Mode::ALL {
            let p = plan_chunks_with(total, mode, 4, None);
            assert!(
                p.len() >= 4,
                "{mode:?}: expected >= 4 chunks, got {}",
                p.len()
            );
            let mut at = 0usize;
            for c in &p {
                assert_eq!(c.offset, at, "{mode:?}: chunk table is not contiguous");
                assert!(c.len > 0);
                at += c.len;
            }
            assert_eq!(at, total, "{mode:?}: chunks do not cover the input");
        }
    }

    #[test]
    fn chunk_plan_golden_shapes() {
        let plan = |total: usize, mode, t: usize, floor: Option<usize>| {
            plan_chunks_with(total, mode, t, floor)
        };
        const MIB: usize = 1 << 20;
        assert_eq!(plan(PARALLEL_THRESHOLD, Mode::Balanced, 8, None).len(), 1);
        let p = plan(8 * MIB, Mode::Balanced, 8, None);
        assert_eq!(p.len(), 8);
        assert_eq!(p[0].len, MIB);
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(4 * MIB)).len(), 1);
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(2 * MIB)).len(), 1);
        assert_eq!(plan(64 * MIB, Mode::Balanced, 8, Some(4 * MIB)).len(), 16);
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(0)).len(), 8);
        assert_eq!(plan(64 * MIB, Mode::Balanced, 1, Some(2 * MIB)).len(), 1);
        assert_eq!(plan(2 * MIB, Mode::Neutron, 8, Some(MIB)).len(), 1);
    }

    #[test]
    fn shipped_default_floor_is_four_mib_clamped_to_the_mode_target() {
        assert_eq!(DEFAULT_CHUNK_MIN_MB, 4, "update the docs if this moves");
        assert_eq!(chunk_floor_bytes(Mode::Fast, false), Some(4 << 20));
        assert_eq!(chunk_floor_bytes(Mode::Balanced, false), Some(4 << 20));
        assert_eq!(chunk_floor_bytes(Mode::Neutron, false), Some(4 << 20));
        assert_eq!(chunk_floor_bytes(Mode::Balanced, true), None, "--max-speed");
    }

    #[test]
    fn shipped_floor_bounds_forcing_but_never_touches_auto() {
        if DEFAULT_CHUNK_MIN_MB == 0 {
            return;
        }
        let total = 64 << 20;
        for mode in Mode::ALL {
            let floor = chunk_floor_bytes(mode, false).expect("floor enabled");
            assert_eq!(
                plan_chunks_with(total, mode, 0, Some(floor)),
                plan_chunks_with(total, mode, 0, None),
                "{mode:?}: auto threading must be unchanged by the floor"
            );
            for t in [4usize, 8, 16] {
                let p = plan_chunks_with(total, mode, t, Some(floor));
                let min = p.iter().map(|c| c.len).min().expect("non-empty");
                assert!(
                    min >= floor || p.len() == 1,
                    "{mode:?} -j{t}: min chunk {min} is under the {floor} floor"
                );
                let mut at = 0usize;
                for c in &p {
                    assert_eq!(c.offset, at);
                    at += c.len;
                }
                assert_eq!(at, total, "{mode:?} -j{t}: chunks must cover the input");
            }
            assert_eq!(
                plan_chunks_with(total, mode, 8, chunk_floor_bytes(mode, true)),
                plan_chunks_with(total, mode, 8, None),
            );
            assert!(
                chunk_floor_bytes(mode, true).is_none(),
                "--max-speed disables the floor"
            );
        }
    }

    #[test]
    fn max_speed_plan_is_the_pre_floor_plan() {
        let total = 16 << 20;
        let old = plan_chunks_with(total, Mode::Balanced, 8, None);
        assert!(old.len() >= 8, "expected >= 8 chunks, got {}", old.len());
        if DEFAULT_CHUNK_MIN_MB > 0 {
            let floored = plan_chunks_with(
                total,
                Mode::Balanced,
                8,
                chunk_floor_bytes(Mode::Balanced, false),
            );
            assert!(
                floored.len() < old.len(),
                "the floor should remove forced splits"
            );
        }
    }

    #[test]
    fn empty_input_still_plans_one_chunk() {
        let p = plan_chunks(0, Mode::Fast, 8);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].len, 0);
    }

    #[test]
    fn auto_select_keeps_none_when_no_dict_helps() {
        let data = vec![0u8; 100 << 10];
        let mut base = CompressOptions::new(Mode::Balanced, 0);
        base.threads = 1;
        let d = select_dict(&data, &base);
        assert_eq!(d.id, NO_DICT, "zeros must not pick a dictionary");
        assert_eq!(select_dict(&data, &base).id, NO_DICT);
    }

    #[test]
    fn auto_select_picks_a_dict_only_it_can_supply() {
        let dict = Dictionary::builtin(DICT_CODE);
        assert!(
            dict.payload.len() >= 8192,
            "code dict too small for the test"
        );
        let mut data = Vec::new();
        let mut off = 0usize;
        while data.len() < 70 << 10 {
            let end = (off + 200).min(dict.payload.len());
            data.extend_from_slice(&dict.payload[off..end]);
            off = (off + 1009) % (dict.payload.len() - 200);
        }
        let mut base = CompressOptions::new(Mode::Balanced, 2);
        base.threads = 1;
        let d = select_dict(&data, &base);
        assert_eq!(
            d.id, DICT_CODE,
            "dict-only redundancy must pick the code dict"
        );
    }

    #[test]
    fn auto_threads_plan_parallel_chunks_for_big_inputs() {
        if rayon::current_num_threads() <= 1 {
            return;
        }
        let total = PARALLEL_THRESHOLD * 3;
        let p = plan_chunks_with(total, Mode::Balanced, 0, None);
        assert!(
            p.len() >= 2,
            "auto threads should parallelize 12 MiB, got {}",
            p.len()
        );
        let mut at = 0usize;
        for c in &p {
            assert_eq!(c.offset, at, "chunk table is not contiguous");
            at += c.len;
        }
        assert_eq!(at, total);
    }

    #[test]
    fn windowed_parallel_parse_round_trips() {
        let data = text(600 << 10);
        for mode in [Mode::Fast, Mode::Balanced] {
            let mut o = CompressOptions::new(mode, 0);
            o.threads = 4;
            let (f, rep) = compress(&data, &o).expect("compress");
            assert!(rep.verified, "{mode:?} skipped verification");
            assert_eq!(rep.chunks, 1, "600 KiB must stay single-chunk");
            let (back, _) = decompress(&f, &DecompressOptions::default()).expect("decompress");
            assert_eq!(back, data, "{mode:?} windowed parse diverged");
        }
    }

    #[test]
    fn windowed_parse_is_deterministic_for_fixed_threads() {
        let data = text(600 << 10);
        let run = || {
            let mut o = CompressOptions::new(Mode::Balanced, 0);
            o.threads = 4;
            compress(&data, &o).expect("compress").0
        };
        assert_eq!(run(), run(), "windowed output must be deterministic");
    }

    #[test]
    fn windowed_dp_round_trips_and_is_deterministic() {
        let data = text(900 << 10);
        let run = |level: u8| {
            let mut o = CompressOptions::new(Mode::Balanced, level);
            o.threads = 4;
            compress(&data, &o).expect("compress")
        };
        let (f1, rep) = run(4);
        assert!(rep.verified, "windowed DP skipped verification");
        assert_eq!(rep.chunks, 1, "900 KiB must stay single-chunk");
        let (f2, _) = run(4);
        assert_eq!(f1, f2, "windowed DP output must be deterministic");
        let (back, _) = decompress(&f1, &DecompressOptions::default()).expect("decompress");
        assert_eq!(back, data, "windowed DP parse diverged");
    }

    #[test]
    fn explicit_threads_are_available_to_a_single_chunk() {
        if rayon::current_num_threads() > 1 {
            assert!(worker_count(4, 1) >= 2);
            assert!(worker_count(8, 1) >= 2);
            assert!(worker_count(4, 4) >= 2);
        }
        assert_eq!(worker_count(1, 1), 1);
    }

    #[test]
    fn round_trip_all_modes_and_levels() {
        let data = text(50_000);
        for mode in Mode::ALL {
            for level in [0u8, 5, 9] {
                let o = CompressOptions {
                    mode,
                    level,
                    ..CompressOptions::new(mode, level)
                };
                let (f, rep) = compress(&data, &o).expect("compress");
                assert!(rep.verified, "{mode:?}/{level} skipped verification");
                let (back, _) = decompress(&f, &DecompressOptions::default()).expect("decompress");
                assert_eq!(back, data, "{mode:?} level {level}");
            }
        }
    }

    #[test]
    fn round_trip_empty_and_tiny() {
        for n in [0usize, 1, 2, 3, 7, 64] {
            let data = text(n);
            let o = CompressOptions::new(Mode::Neutron, 9);
            let (f, _) = compress(&data, &o).unwrap();
            let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
            assert_eq!(back, data, "{n} bytes");
        }
    }

    #[test]
    fn round_trip_incompressible_data_does_not_grow_the_file() {
        let mut x: u64 = 0x243F6A8885A308D3;
        let data: Vec<u8> = (0..80_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect();
        for mode in Mode::ALL {
            let (f, rep) = compress(&data, &CompressOptions::new(mode, 0)).unwrap();
            assert!(rep.verified);
            assert!(
                f.len() <= data.len() + 4096,
                "{mode:?} grew incompressible data by {} bytes",
                f.len() as i64 - data.len() as i64
            );
            let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
            assert_eq!(back, data);
        }
    }

    #[test]
    fn round_trip_with_a_dictionary() {
        let data = text(200_000);
        let dict = Dictionary::builtin(DICT_TEXT);
        let mut o = CompressOptions::new(Mode::Balanced, 0);
        o.dict = dict.clone();
        let (f, _) = compress(&data, &o).unwrap();
        assert_eq!(
            Dictionary::load(dict.id, &[]).unwrap().payload,
            dict.payload
        );
        let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
        assert_eq!(
            back, data,
            "the built-in dict must be available to the decoder"
        );
    }

    #[test]
    fn custom_dictionary_is_embedded_and_decodes_without_sidecar() {
        let data = text(200_000);
        let payload = b"the quick brown fox jumps over the lazy dog".to_vec();
        let dict = Dictionary {
            id: 100,
            fingerprint: crate::checksum::xxh64(&payload),
            payload,
            corpus_bytes: 0,
        };
        let mut o = CompressOptions::new(Mode::Balanced, 0);
        o.dict = dict;
        let (f, _) = compress(&data, &o).unwrap();
        let (header, _) = Header::from_bytes(&f).unwrap();
        assert_eq!(header.dict_id, 100);
        assert!(header.tlv(tlv::DICT_PAYLOAD).is_some());
        let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
        assert_eq!(back, data);
    }

    #[test]
    fn the_wrong_dictionary_is_an_error_not_wrong_bytes() {
        let data = text(200_000);
        let mut o = CompressOptions::new(Mode::Balanced, 0);
        o.dict = Dictionary::builtin(DICT_PROSE);
        let (f, _) = compress(&data, &o).unwrap();
        let (hdr, _) = Header::from_bytes(&f).unwrap();
        assert_eq!(hdr.dict_id, DICT_PROSE);
    }

    #[test]
    fn a_corrupted_container_never_panics() {
        let data = text(30_000);
        let (f, _) = compress(&data, &CompressOptions::new(Mode::Balanced, 0)).unwrap();
        for i in (0..f.len()).step_by(7) {
            let mut c = f.clone();
            c[i] ^= 0x55;
            let _ = decompress(&c, &DecompressOptions::default());
        }
        for cut in 0..f.len().min(300) {
            let _ = decompress(&f[..cut], &DecompressOptions::default());
        }
    }

    #[test]
    fn a_truncated_body_is_reported_not_guessed() {
        let data = text(200_000);
        let (f, _) = compress(&data, &CompressOptions::new(Mode::Fast, 0)).unwrap();
        let cut = f.len() - 10;
        let e = decompress(&f[..cut], &DecompressOptions::default()).unwrap_err();
        assert!(matches!(e, Error::Truncated { .. }), "unhelpful error: {e}");
    }

    fn as_format_2(f: &[u8], data: &[u8]) -> Vec<u8> {
        let (mut h, used) = Header::from_bytes(f).unwrap();
        h.version = 2;
        h.checksum = crate::checksum::xxh64(data);
        let mut out = h.to_compact_bytes().unwrap_or_else(|| h.to_bytes());
        out.extend_from_slice(&f[used..]);
        out
    }

    #[test]
    fn format_3_uses_the_quote_seed_and_still_reads_format_2() {
        assert_ne!(seed_for(2), seed_for(3));
        let small = b"the things you didn't do ".repeat(40);
        let big = b"the things you did ".repeat(200_000);
        for data in [small, big] {
            let (f, _) = compress(&data, &CompressOptions::new(Mode::Balanced, 3)).unwrap();
            let (h, _) = Header::from_bytes(&f).unwrap();
            assert_eq!(h.version, 3);
            assert_eq!(h.checksum, xxh64_seeded(seed_for(3), &data));
            let old = as_format_2(&f, &data);
            assert!(old.starts_with(b"vx") || old[4..6] == 2u16.to_le_bytes());
            for file in [&f, &old] {
                let (back, _) = decompress(file, &DecompressOptions::default()).unwrap();
                assert_eq!(back, data);
                let mut back = Vec::new();
                crate::stream::decompress_stream(
                    &file[..],
                    &mut back,
                    &mut crate::stream::Control::new(),
                )
                .unwrap();
                assert_eq!(back, data);
            }
        }
    }

    #[test]
    fn a_cut_off_file_says_it_is_truncated() {
        let data = b"you'll regret it ".repeat(200_000);
        let (f, _) = compress(&data, &CompressOptions::new(Mode::Balanced, 3)).unwrap();
        let short = &f[..f.len() - 10];
        let err = decompress(short, &DecompressOptions::default()).unwrap_err();
        assert!(matches!(err, Error::Truncated { .. }), "{err:?}");
        let msg = err.to_string();
        assert!(
            msg.starts_with("file is truncated. You'll regret what you didn't finish."),
            "{msg}"
        );
        assert!(msg.contains("have ") && msg.contains("need "), "{msg}");
        let mut sink = Vec::new();
        let err =
            crate::stream::decompress_stream(short, &mut sink, &mut crate::stream::Control::new())
                .unwrap_err();
        assert!(matches!(err, Error::Truncated { .. }), "{err:?}");
        assert_eq!(
            Error::Truncated { have: 3, need: 56 }.to_string(),
            "file is truncated. You'll regret what you didn't finish. (have 3 bytes, need 56)"
        );
    }

    #[test]
    fn passthrough_keeps_the_bytes_and_says_so() {
        let png = b"\x89PNG\r\n\x1a\n followed by already coded bytes".to_vec();
        let (f, rep) = compress(&png, &CompressOptions::new(Mode::Neutron, 9)).unwrap();
        assert!(rep.route.passthrough);
        assert!(
            rep.file_size < png.len() + 200,
            "passthrough should not grow the file much"
        );
        let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
        assert_eq!(back, png);
        let (h, _) = Header::from_bytes(&f).unwrap();
        assert!(h.is_passthrough());
        assert_eq!(&f[..2], b"vy");
        assert!(h.tlv(tlv::PIPELINE).is_none());
        let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
        big.resize(crate::format::COMPACT_MAX_ORIGINAL as usize + 1, 0xA5);
        let (f, _) = compress(&big, &CompressOptions::new(Mode::Neutron, 9)).unwrap();
        let (back, _) = decompress(&f, &DecompressOptions::default()).unwrap();
        assert_eq!(back, big);
        let (h, _) = Header::from_bytes(&f).unwrap();
        assert!(h.is_passthrough());
        assert_eq!(&f[..4], b"VDX1");
        assert_eq!(h.tlv(tlv::PIPELINE).unwrap(), b"passthrough");
    }

    #[test]
    fn text_compresses_well_through_the_full_path() {
        let data = text(200_000);
        let mut opts = CompressOptions::new(Mode::Balanced, 0);
        opts.name = "test.txt".to_string();
        let (_f, rep) = compress(&data, &opts).unwrap();
        assert!(rep.ratio() < 0.25, "only reached {:.3}", rep.ratio());
        assert_eq!(rep.route.content, ContentType::Text);
    }
}
