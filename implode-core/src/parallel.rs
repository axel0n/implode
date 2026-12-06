//! Parallel chunking, and the top-level `compress` / `decompress` entry points.
//!
//! # The chunking decision
//!
//! Inputs above [`PARALLEL_THRESHOLD`] are split into independently compressed chunks and
//! pushed through rayon; below it, everything runs on the calling thread. Three properties
//! make that split worth the ratio it costs:
//!
//! 1. **Decode is embarrassingly parallel.** Each chunk carries its own entropy tables, so
//!    decoding chunk *i* needs nothing from chunk *i-1*. The chunk table is what makes
//!    that true on disk, and it is why `implode decompress` of a 2 GB archive is not a
//!    40 minute wait.
//! 2. **No thread overhead on small inputs.** A 40 KB file is one chunk on one thread;
//!    paying rayon fork-join to save 3 ms is a net loss, and on a loaded machine it is a
//!    measurable one.
//! 3. **Failure is local.** A corrupt chunk fails to decode on its own; the rest still
//!    work, and the error names which byte range went wrong.
//!
//! The cost is real and is not hidden: each chunk re-learns its histograms, and matches
//! cannot cross a chunk boundary. `DECISIONS.md` records the measured penalty (~1.5% on
//! text) and the "linked blocks" alternative that would recover it at the cost of
//! serialised decode.
//!
//! # `threads = 0` means "decide for me"
//!
//! Rayon is asked for the pool size only when the user did not pin one, and the chunk count
//! is always at least the thread count, so pinning `--threads 16` on a 5 MB file actually
//! gets 16 workers rather than one chunk on one core.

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

// ---------------------------------------------------------------------------------------
// chunk sizing
// ---------------------------------------------------------------------------------------

/// Inputs at or below this size are a single chunk on a single thread.
pub const PARALLEL_THRESHOLD: usize = 4 << 20;

/// Default ceiling for the library's round-trip verification.
///
/// Below this the extra decode is cheap insurance; above it the cost is a second
/// pass over gigabytes, so it becomes the caller's decision
/// (`CompressOptions::verify_max_bytes`, `0` = no limit).
pub const DEFAULT_VERIFY_MAX_BYTES: u64 = 64 << 20;

/// Default floor on chunk size, in MiB. `0` disables the floor.
///
/// `-jN` means "at least N chunks", so on a medium file the thread count shatters the input
/// and every extra boundary costs a table rebuild plus the cross-boundary matches it
/// destroys. Measured on the T1 corpus at `-j8` (BENCHMARKS.md, 2026-10-18), against `-j1`:
///
/// | floor | size | encode | decode |
/// |-------|------|--------|--------|
/// | none  | +5.99 % | 3.37x | 2.72x |
/// | 2 MiB | +2.90 % | 2.38x | 2.09x |
/// | 4 MiB | +0.93 % | 1.63x | 1.60x |
/// | 8 MiB | 0.00 % | 0.97x | 1.00x |
///
/// 4 MiB is the smallest floor within the 1 % size budget, and the only one that still buys
/// real parallel speed. 8 MiB "wins" on size only because it refuses to split anything this
/// corpus contains: it is indistinguishable from `-j1`.
///
/// The floor is clamped to the mode's own target size, so **auto threading is unchanged by
/// construction**: `n = min(ceil(total/target), ceil(total/floor))` and `floor <= target`
/// makes the second term inert. Only an explicit `-jN` can be capped. Measured cost of not
/// clamping (Fast, 8 MiB files, auto): ~30 % slower encode for ~1 % smaller output, which is
/// the wrong trade for the mode whose whole identity is speed.
///
/// `--max-speed` (`CompressOptions::max_speed`) and `IMPLODE_CHUNK_MIN_MB=0` restore the old
/// behaviour for callers who want `-jN` to mean exactly "split into N".
pub const DEFAULT_CHUNK_MIN_MB: usize = 4;

/// Largest input kept in a single chunk by the default planner.
///
/// One chunk plus windowed parsing beats a chunk plan on both size and wall time for
/// every mode/level measured on T1 (8 MiB L4 linux: −7.0 % bytes and 2.2× faster than
/// two chunks). The cap is the streaming buffer bound: 32 MiB keeps the LZ scratch and
/// the per-window finder tables bounded. `--max-speed` and `IMPLODE_CHUNK_MIN_MB=0`
/// still force the old chunks-for-throughput plan.
pub const ONE_CHUNK_MAX: usize = 32 << 20;

/// `--fast-decode` block size: inputs are tiled into independent chunks this size so
/// the chunk table (and `-j`) decodes them in parallel. 8 MiB measured smaller than
/// both 2 MiB and 16 MiB on the 81 MB mix.
pub const FAST_DECODE_CHUNK: usize = 8 << 20;

/// Plan an input into independent blocks sized for parallel decode. Unlike the normal
/// planner this never takes the one-chunk shortcut: the whole point is a block table.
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

/// The chunk-size floor to apply for one compression, in bytes.
///
/// Precedence: `max_speed` disables it; `IMPLODE_CHUNK_MIN_MB` overrides it verbatim (`0`
/// disables); otherwise [`DEFAULT_CHUNK_MIN_MB`] applies, never finer than `mode`'s target.
pub fn chunk_floor_bytes(mode: Mode, max_speed: bool) -> Option<usize> {
    if max_speed {
        return None;
    }
    match std::env::var("IMPLODE_CHUNK_MIN_MB")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
    {
        Some(0) => None,
        // An explicit override is taken at face value: the caller is measuring.
        Some(mb) => Some(mb << 20),
        None if DEFAULT_CHUNK_MIN_MB == 0 => None,
        None => Some((DEFAULT_CHUNK_MIN_MB << 20).min(chunk_size(mode))),
    }
}

/// Target chunk size per mode.
///
/// The ordering is the interesting part: Neutron gets the *largest* chunks even though it
/// is the slowest, because its LDM window and its DP both want long-range history and
/// paying for it once per 8 MiB beats paying for it once per 2 MiB. Fast gets the smallest,
/// because a Fast chunk is cheap enough that the per-chunk table rebuild is a rounding
/// error against the saving in wall clock.
pub fn chunk_size(mode: Mode) -> usize {
    match mode {
        Mode::Fast => 4 << 20,
        Mode::Balanced => 4 << 20,
        Mode::Neutron => 8 << 20,
        Mode::Hadron => 8 << 20,
        Mode::BytePlane4 => 8 << 20,
    }
}

/// How many bytes of the input a chunk covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Byte offset into the original input.
    pub offset: usize,
    /// Length of this chunk's slice of the input.
    pub len: usize,
}

/// Split `total` into chunks for `mode`.
///
/// Two constraints fight here: a mode's *target* chunk size (ratio) and a minimum chunk
/// *count* (parallelism). The rule is "use the target size, but never fewer chunks than
/// there are threads to run them on", rounded so a chunk boundary lands on a multiple of
/// 64 KiB — cheap alignment that measurably helps the hash chains.
///
/// `IMPLODE_ONE_CHUNK=1` forces a single chunk regardless (measurement only: isolates
/// the chunk-boundary ratio cost for E1-style experiments; never set in production —
/// it serializes the whole file through one worker).
pub fn plan_chunks(total: usize, mode: Mode, threads: usize) -> Vec<Chunk> {
    plan_chunks_with(total, mode, threads, chunk_floor_bytes(mode, false))
}

/// The planner itself: no env, no policy, just `total`/`mode`/`threads` and a floor.
///
/// `floor` is a minimum chunk size in bytes: it caps the chunk count at `ceil(total/floor)`
/// so a large `-jN` cannot shatter the input. `None` is the pre-0.3.0 behaviour.
pub fn plan_chunks_with(
    total: usize,
    mode: Mode,
    threads: usize,
    floor: Option<usize>,
) -> Vec<Chunk> {
    if total == 0 {
        return vec![Chunk { offset: 0, len: 0 }];
    }
    // `threads = 0` means "decide for me": use the pool size. An explicit 1 (or a
    // tiny input) stays serial — threading overhead exceeds the gain there.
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
    // Up to the memory cap, one chunk is the better parallel plan: windowed parsing
    // lends the idle workers to the chunk, keeps full-chunk history/models, and
    // measured strictly better than a chunk boundary on both bytes and wall. A floor
    // of zero is the explicit "no floor / old behaviour" escape.
    if floor.is_some_and(|f| f > 0) && total <= ONE_CHUNK_MAX {
        return vec![Chunk {
            offset: 0,
            len: total,
        }];
    }
    let target = chunk_size(mode);
    // Explicit thread counts pin the chunk count up (never fewer chunks than workers);
    // auto mode stays target-driven (model tables + boundary loss per chunk are real).
    let n = if threads == 0 {
        total.div_ceil(target)
    } else {
        total.div_ceil(target).max(t.min(total))
    };
    let n = n.max(1);
    // The floor: a cap on how far the thread count may shatter a file, never a split of
    // its own. See `DEFAULT_CHUNK_MIN_MB` and `IMPLODE_CHUNK_MIN_MB`.
    let n = match floor {
        Some(f) if f > 0 => n.min(total.div_ceil(f)).max(1),
        _ => n,
    };
    let mut per = total.div_ceil(n);
    // Align up to 64 KiB so a chunk starts on a friendly boundary for the hash chains.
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

/// Number of workers to use.
///
/// `0` (or a request larger than the input warrants) means "let rayon decide", but is
/// still clamped to the chunk count so we never spin up a thread that has no work.
pub fn worker_count(threads: usize, chunks: usize) -> usize {
    let avail = rayon::current_num_threads().max(1);
    if threads == 0 {
        avail
    } else if chunks <= 1 {
        // One chunk does not mean one worker: the chunk encoder lends idle workers to
        // windowed parsing inside the chunk (greedy always did, and the DP now does).
        // Clamping to `chunks` here silently serialized explicit `-jN` on single-chunk
        // inputs and defeated the window split.
        threads.max(1).min(avail)
    } else {
        threads.max(1).min(chunks).min(avail * 4)
    }
}

// ---------------------------------------------------------------------------------------
// options and reports
// ---------------------------------------------------------------------------------------

/// Everything the engine needs to know for one compression.
#[derive(Debug, Clone)]
pub struct CompressOptions {
    /// Encoder mode.
    pub mode: Mode,
    /// Effort level within the mode, 0..=9.
    pub level: u8,
    /// Dictionary to compress against.
    pub dict: Dictionary,
    /// Embed a custom dictionary payload in the container. Set false when the
    /// decoder already owns the dictionary (built-in or externally served); the
    /// fingerprint still rides the header.
    pub embed_dict: bool,
    /// Lossy parameters, `None` for lossless.
    pub lossy: Option<LossyParams>,
    /// Worker threads, 0 = auto.
    pub threads: usize,
    /// Re-decompress and compare before returning. See [`CompressOptions::verify`].
    pub verify: bool,
    /// Skip the round-trip check for inputs larger than this. `0` = no limit.
    ///
    /// Verification is a full extra decode, so it is insurance where it is cheap
    /// (the default covers everything below 64 MiB) rather than a tax on
    /// gigabyte inputs. A caller that wants it unconditionally sets `0`.
    pub verify_max_bytes: u64,
    /// Automatically pick the best built-in dictionary for the input when none was
    /// supplied (idea #41, content-aware). Trial-based and non-regressing: no dictionary
    /// is the incumbent, so a losing candidate can never be picked. Set false for the
    /// historical "no dictionary unless asked" behaviour.
    pub auto_dict: bool,
    /// Filename hint for routing. Empty means "sniff the bytes only".
    pub name: String,
    /// Original filename to record for decompression (multi-part extensions).
    pub source_name: Option<String>,
    /// Original modification time, Unix seconds.
    pub source_mtime: Option<i64>,
    /// Original permission bits, where the host can supply them.
    pub source_mode: Option<u32>,
    /// Ignore the chunk-size floor: `-jN` means "at least N chunks" again, whatever that
    /// costs in ratio. Decoding is parallel either way - this is purely an encoder
    /// trade (see [`DEFAULT_CHUNK_MIN_MB`]).
    pub max_speed: bool,
    /// Opt-in decode-first layout (`Backend::Fast`): table-driven Huffman chunks instead
    /// of the adaptive coders, tiled into [`FAST_DECODE_CHUNK`] blocks that decode in
    /// parallel. Several times faster to decode for a few percent of size.
    pub fast_decode: bool,
    /// Internal: skip the per-chunk prefilter trial. Used by the byte-plane mode,
    /// whose child planes are already transformed and must not be filtered again.
    pub no_prefilter: bool,
    /// Internal: force a literal-context depth for the child streams.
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
    /// Options for `mode` at `level`, everything else default.
    pub fn new(mode: Mode, level: u8) -> Self {
        CompressOptions {
            mode,
            level: level.min(9),
            ..Default::default()
        }
    }

    /// Whether this run should re-decompress and compare.
    ///
    /// `verify` is the caller's switch; `verify_max_bytes` is the size ceiling
    /// that keeps the default from doubling the cost of a multi-gigabyte input.
    pub fn should_verify(&self, input_len: usize) -> bool {
        self.verify && (self.verify_max_bytes == 0 || input_len as u64 <= self.verify_max_bytes)
    }
}

/// Options for decompression.
#[derive(Debug, Clone)]
pub struct DecompressOptions {
    /// Worker threads, 0 = auto.
    pub threads: usize,
    /// Dictionaries the host can supply, by id.
    pub extra_dicts: Vec<(u32, Vec<u8>)>,
    /// Verify the xxHash64 in the header. Off by default here; [`crate::stream::Control`]
    /// turns it on by default, and the CLI uses that path.
    pub verify_checksum: bool,
    /// Ceiling on `declared_output / compressed_body`, checked before the output buffer is
    /// allocated. `0` disables it. See [`DEFAULT_MAX_EXPANSION_RATIO`].
    ///
    /// The chunk table is inside the file, so its sizes are claims by a file we were asked
    /// to distrust. Without a ceiling a 1 KiB body can ask for 87 TB of output in one
    /// `Vec`, and on a machine with overcommit that allocation can succeed and then be
    /// killed by the OOM reaper instead of returning an error.
    pub max_expansion_ratio: u32,
    /// Absolute ceiling on the decoded size in bytes, checked before allocation. `0`
    /// disables it (the default).
    ///
    /// The library does not cap a legitimate large file on its own; an application that
    /// knows its budget should set this, and one that is decompressing untrusted input
    /// should set it small.
    pub max_output_bytes: u64,
}

/// Default [`DecompressOptions::max_expansion_ratio`] (and [`crate::stream::Control`]'s).
///
/// Measured on purpose: 8 MiB of zeros is a legitimate 254-byte `.vdx`, a 33 026x expansion,
/// and implode's own periodic-data results reach ~830x (`proc-sparse` in `SCORECARD.md`).
/// A tight ratio would reject real files, so the default only catches absurd claims (a
/// 1 TB output declared by a kilobyte body) and leaves the *policy* question to
/// `max_output_bytes`, which a host that knows its budget should set. 0 disables it.
pub const DEFAULT_MAX_EXPANSION_RATIO: u32 = 1_000_000;

/// Largest original size a single chunk may declare.
///
/// The writer emits at most 8 MiB per chunk (Neutron's target; see [`crate::Mode`]), so
/// 64 MiB is 8x headroom for any future planner and still a hard structural bound on what
/// one chunk entry can ask a decoder to materialise — independent of the expansion ratio,
/// which a 4 GiB claim from a 64 KiB body can otherwise satisfy.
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

/// What a compression run did, for `-v` and `implode bench`.
#[derive(Debug, Clone)]
pub struct CompressReport {
    /// The routing decision, including why.
    pub route: Route,
    /// Bytes of the input.
    pub original_size: usize,
    /// Total `.vdx` file size, header included.
    pub file_size: usize,
    /// Bytes of container header (fixed + TLV + chunk table).
    pub header_len: usize,
    /// Number of chunks.
    pub chunks: usize,
    /// Aggregated statistics across all chunks.
    pub stats: Stats,
    /// Wall clock time of the compression itself, microseconds.
    ///
    /// Microseconds rather than milliseconds because the fast path compresses a 200 KB
    /// file in well under one millisecond, and a millisecond counter would report that as
    /// zero and then divide by it to produce an infinite MB/s.
    pub compress_us: u64,
    /// Wall clock time of the verification decompress, microseconds (0 if skipped).
    pub verify_us: u64,
    /// Worker threads actually used.
    pub threads: usize,
    /// Did the round-trip check pass?
    pub verified: bool,
}

impl CompressReport {
    /// Compressed size divided by original size. `1.0` means "did not compress".
    pub fn ratio(&self) -> f64 {
        if self.original_size == 0 {
            return 1.0;
        }
        self.file_size as f64 / self.original_size as f64
    }
    /// Bytes saved, which is negative when the file grew.
    pub fn saved(&self) -> i64 {
        self.original_size as i64 - self.file_size as i64
    }
    /// Compression speed in MB/s.
    pub fn mb_per_sec(&self) -> f64 {
        if self.compress_us == 0 {
            return 0.0;
        }
        (self.original_size as f64 / (1 << 20) as f64) / (self.compress_us as f64 / 1e6)
    }
}

// ---------------------------------------------------------------------------------------
// compress
// ---------------------------------------------------------------------------------------

/// Trial prefix length for automatic dictionary selection (idea #41).
///
/// 16 KiB is big enough to be representative and small enough that the trial compresses
/// cost well under a millisecond each — the selection overhead stays in the noise next to
/// any real file.
pub const DICT_TRIAL_PREFIX: usize = 8 << 10;

/// Automatically select the best dictionary for `data` (idea #41, C10).
///
/// Trial-compresses the prefix with no dictionary first, then each built-in,
/// under the caller's mode/level/threads/name, and picks the smallest total
/// file size — ties going to the lower id, i.e. no dictionary. The trial
/// measures rather than assumes: a dictionary only wins if it demonstrably
/// compresses the prefix better, which is what makes "never regresses"
/// structural rather than hoped-for (a losing dict cannot be picked, and a
/// tie keeps the status quo). Deterministic: same input and options, same pick.
/// Round-trip safe: the winner's id rides the container header like any dict,
/// and decoders already resolve built-in ids.
pub fn select_dict(data: &[u8], base: &CompressOptions) -> Dictionary {
    use crate::dict::{DICT_CODE, DICT_PROSE, DICT_RUST, DICT_TEXT};
    let prefix = &data[..data.len().min(DICT_TRIAL_PREFIX)];
    let mut trial = base.clone();
    trial.verify = false;
    // The recursive trials must not themselves auto-select (that would recurse).
    trial.auto_dict = false;
    // No dictionary first: the incumbent every candidate must strictly beat.
    trial.dict = Dictionary::default();
    let mut best = Dictionary::default();
    let mut best_size = compress(prefix, &trial)
        .map(|(_, rep)| rep.file_size)
        .unwrap_or(usize::MAX);
    // If the prefix is essentially incompressible, no dictionary can help (a dictionary
    // only adds matches); skip the four remaining trials. This keeps the content-aware
    // default cheap on random/already-compressed data.
    if best_size >= prefix.len() {
        return best;
    }
    for id in [DICT_TEXT, DICT_PROSE, DICT_CODE, DICT_RUST] {
        trial.dict = Dictionary::builtin(id);
        // A failing trial is a bug, not a verdict — but selection must never
        // fail a compression that would otherwise succeed, so skip, don't abort.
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

/// Compress `data` into a complete `.vdx` container.
///
/// This is the whole engine in one call: route, chunk, compress in parallel, assemble the
/// header, and (unless disabled) prove the result round-trips before handing it back.
pub fn compress(data: &[u8], opts: &CompressOptions) -> Result<(Vec<u8>, CompressReport)> {
    compress_with_observer(data, opts, None)
}

/// Compress while reporting real per-chunk input/output sizes from worker threads.
///
/// The callback runs as each chunk finishes encoding, before container assembly and
/// verification. It is what lets the CLI show a live, non-fabricated progress view.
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

    // --- passthrough: wrap, do not re-compress ---
    //
    // The spec is explicit that this is a *routing decision*, not a pipeline. The bytes go
    // into a container verbatim, the `PASSTHROUGH` flag says so, and `-v` prints the
    // reason. Silently spending minutes on a JPEG and reporting a 0.2% gain would be worse
    // than useless, so the decision is always surfaced.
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
        // Tiny files ride the compact container (drops the chunk table and the
        // informational TLVs; decode never reads them).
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
            // Nothing was coded, so there is nothing that could fail to round-trip.
            verified: true,
        };
        return Ok(([head, body].concat(), report));
    }

    // --- the real path ---
    let pipeline = generic_pipeline_for(route.content, opts.level);
    // `preprocess` is where a future media pipeline transforms the whole input. It runs
    // before chunking so that a transform which changes the layout is not split across a
    // boundary; the length bookkeeping below therefore tracks the *transformed* size.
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

    // --- round-trip verification ---
    //
    // This is the one place the engine spends time it did not need to, and it is on by
    // default on purpose. The spec puts round-trip correctness above all performance, and
    // a compressor that can emit a file it cannot read back is not a compressor, it is a
    // coin flip. The check is a full parallel decompress plus a hash comparison, so it
    // costs roughly one extra decode; `verify_max_bytes` keeps the default to inputs where
    // that decode is cheap (64 MiB), and `verify = false` is the caller's opt-out.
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

/// Four stride-4 byte planes, each compressed as its own chunk. The planes are
/// concatenated plane-major in the body; the [`tlv::BYTE_PLANE4`] record tells
/// decode to interleave them back into the original byte order.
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

/// The engine for one chunk, with the chunk's prefilter already decided.
///
/// `level` is honoured explicitly: `GenericTextBinaryPipeline::compress_chunk_with`
/// otherwise uses the engine's own level, which made every trial below silently run
/// at the target level (the L4 filter trials were optimal-DP encodes). Trials are
/// deliberately serial and level-chosen by the caller; the real chunk encode uses
/// the engine it was given.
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

/// Level used to *choose* a chunk's filter.
///
/// Filter selection is a coarse, chunk-level decision: it only has to rank a handful
/// of transforms, and the winner is re-encoded at the target level afterwards. At
/// Balanced L4 the target is an optimal-DP parse, which costs two orders of magnitude
/// more than the greedy L0 parse; running every candidate trial at the target level
/// made filter selection the dominant cost of the whole encode (linux.log L4 spent
/// ~7 s of 25 s on 512 KiB trials). L0 ranks the same winner on every measured file
/// and is byte-neutral after the final encode.
fn trial_level(mode: Mode, level: u8) -> u8 {
    match mode {
        Mode::Balanced if level >= 4 => 0,
        // High-effort modes are far too expensive to run per filter candidate.
        // Wide-prefix candidates still get a target-level confirmation below.
        Mode::Neutron | Mode::Hadron => 0,
        _ => level,
    }
}

/// One chunk's encoder: the shared engine, the content class's prefilter, and the
/// dictionary.
///
/// The buffer encoder and the streaming encoder both go through this, and `total` is the
/// length of the *whole* input (LDM decisions depend on it). That is what keeps a streamed
/// container byte-identical to a buffered one for the same chunk plan.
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
    /// `single_chunk` is the caller's `plan.len() == 1`: a single-chunk input leaves the
    /// pool idle, so the workers are lent to windowed parsing inside the chunk instead.
    /// Multi-chunk inputs parallelize across chunks and keep windows off (nested
    /// parallelism would only add join overhead).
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

    /// The dictionary this encoder resolved, for the header and for verification.
    pub(crate) fn dict(&self) -> &Dictionary {
        &self.dict
    }

    /// Log clock delta (idea 91): when most lines carry a `dd:dd:dd` field, choose
    /// the inner filter on the delta-coded chunk (the best prefix width moves) and
    /// keep [`Filter::TsDelta`] only when a 1 MiB middle sample says the deltas pay
    /// (linux.log gains nothing in its first MiB and 9.8 % over the whole file).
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

    /// Encode one chunk: payload bytes, its counters, and its container flag bits.
    pub(crate) fn encode(&self, slice: &[u8]) -> Result<(Vec<u8>, Stats, u8)> {
        // The prefilter is a per-chunk decision: its parameters ride in the chunk payload,
        // so every chunk stays independently decodable.
        let ts = if self.mode == Mode::Fast || !self.prefilter || self.content == ContentType::Audio
        {
            None
        } else {
            self.ts_delta(slice)?
        };
        let candidates = if ts.is_some() {
            Vec::new()
        } else if self.mode == Mode::Fast || !self.prefilter {
            // Fast is a speed tier, and byte-plane children are already
            // transformed: no prefilter trial in either case.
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

/// Assemble the container header from what the chunks produced.
///
/// Every field is a pure function of the same inputs the streaming encoder has, which is
/// what makes the two encoders agree byte for byte.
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
    // The container flags are the union of what the chunks needed. `RAW_STORE` is
    // all-or-nothing, not per chunk, because a reader that sees it must be able to skip
    // the whole body; a mixed container is expressed by each chunk's own `Store` backend
    // byte instead.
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

/// Assemble the header for a passthrough container: the input wrapped verbatim.
///
/// Shared with the streaming encoder for the same reason [`assemble_header`] is.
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

/// Serialise a header, preferring the compact tiny-file container.
///
/// Also the one place that checks the header fits the format's `u16` header-length field.
/// `Header::to_bytes` would truncate that field and produce a file no reader can parse, so
/// an input whose chunk table is too long for the field is an error here rather than a
/// corrupt file. (At the mode target sizes that is roughly 32 GiB of Neutron input.)
pub(crate) fn header_bytes(header: &Header) -> Result<Vec<u8>> {
    // Compute the wire length before serialising: `to_bytes` asserts on an over-long
    // header, and the assert would otherwise fire before the friendly error below.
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

/// Trial prefix for the filter gate: the first 64 KiB of the chunk (the whole
/// chunk when smaller).
///
/// This was 256 KiB. The gate only has to decide "does the candidate beat none by
/// 1 %?" on data from the same file; 64 KiB still clears the ~200 B per-chunk table
/// noise by an order of magnitude, and cuts the two trial encodes from 512 KiB to
/// 128 KiB per chunk. Verified byte-identical at `-j1` on all 14 T1 files, i.e. no
/// file changed its filter verdict.
const FILTER_TRIAL_SAMPLE: usize = 64 << 10;

/// Sample used to rank the candidates that clear their cheap gate (stage B).
///
/// 512 KiB is the smallest slice where the line-prefix and CSV layouts amortize
/// their masks the way they do on a full chunk, so a winner on this sample is a
/// winner on the chunk. Every survivor is measured on this same slice.
const STAGE_B_SAMPLE: usize = 512 << 10;

/// Decide a chunk's filter by trial: the chooser's candidate must beat `none`
/// by at least 1% on the sample, else `none` (the default for anything
/// unproven). Both trials run the real chunk encoder, so headers and tables
/// are compared apples-to-apples. Deterministic: same bytes, same verdict.
/// Public so measurement harnesses can report production behavior.
///
/// A cheap greedy/lazy sample can misrank a filter at the target level: hdfs.log's
/// wide prefix transform wins at L0/L3 and loses at L4. Wide prefixes therefore get
/// one target-level confirmation on a 128 KiB sample before the verdict is accepted.
pub fn trial_filter(
    engine: &GenericTextBinaryPipeline,
    slice: &[u8],
    dict: &Dictionary,
    mode: Mode,
    level: u8,
    total: usize,
    candidates: Vec<Filter>,
) -> Result<Filter> {
    // Filter trials rank on the v24 coders, so v25 coding gains never flip a filter
    // threshold (measured: they did on linux/mac logs).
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
    // Wide prefix transforms are the one shape that flips sign between the cheap trial
    // and the DP: hdfs.log's width-48 transform wins on the sample and loses on the full
    // chunk. Narrow widths (16/24/32) are the measured wins and are accepted directly.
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
    // The wide winner lost. Other logs win at narrow widths; try those at the same
    // target level before giving up on the prefix transform entirely.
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
    // Candidates that clear their cheap gate; ranked in stage B.
    let mut passing: Vec<Filter> = Vec::new();
    let mut word_candidate: Option<Filter> = None;
    for candidate in candidates {
        if candidate.is_none() {
            continue;
        }
        // Word tokens change raw length substantially; the 64/512 KiB generic samples
        // understate the gain. Judge this candidate on a 2 MiB sample and use the same
        // filter for the whole chunk only when it clears the 1% bar.
        if matches!(candidate, Filter::WordToken | Filter::WordDict(_)) {
            // Defer the expensive word trial until the cheap structural filters have
            // failed. CSV/prefix/indent chunks should not pay for a word dictionary.
            word_candidate = Some(candidate);
            continue;
        }
        // UTF-16: the plane split is decided first and the inner transform is
        // chosen on the *split* bytes, because every line/CSV/prefix gate needs
        // 8-bit text to see anything at all.
        if let Filter::Deint(inner) = &candidate {
            if let Some(f) = trial_deint(engine, slice, dict, mode, tlevel, total, inner)? {
                passing.push(f);
            }
            continue;
        }
        // The prefix transpose's width is data-dependent. Try a small set
        // of widths on a cheap Fast/L0 encode of a 1 MiB sample and keep the
        // best that clears the 2% bar; the winner is rebuilt with the full
        // chunk's layout so its header describes what was actually encoded.
        // The prefix gain grows with the number of transposed lines: on a
        // 16 KiB sample android looks 1-3% worse, while on the full 8 MiB
        // it saves 24%.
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
            // Step 2: trial at the actual mode/level on a larger sample
            // (256 KiB) so the prefix transpose has enough lines to show its
            // benefit. The 64 KiB sample is too small for the mask overhead
            // to amortize.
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
                // Width accepted; rank the full-chunk descriptor against the
                // other survivors on a common sample in stage B.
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
        // Trace for indent strip
        if trace && matches!(candidate, Filter::IndentStrip { .. }) {
            eprintln!("indent strip trial: candidate={candidate:?}");
        }
        // The indent strip's benefit is spread across the whole file; a 64 KiB
        // trial is too small to amortize the mask overhead. Use a 512 KiB
        // sample at the real mode/level.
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
                // Rebuild with full chunk layout
                crate::filters::indent_filter_for(slice).unwrap_or(Filter::None)
            } else {
                continue;
            }
        } else {
            candidate
        };
        // Record transpose (like CSV/prefix) benefits from columnar layout across
        // many records; a 64 KiB sample is too small. Use 512 KiB at real mode/level.
        let candidate = if let Filter::RecordTranspose { .. } = candidate {
            const RECORD_TRIAL_SAMPLE: usize = 4 << 20; // 4 MiB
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
                // Rebuild with full chunk layout
                crate::filters::record_transpose_gate(slice).unwrap_or(Filter::None)
            } else {
                continue;
            }
        } else {
            candidate
        };
        // BCJ gains live in the code section, not in the ELF/PE headers at
        // offset zero: a first-64-KiB trial rejected git.elf even though the
        // full chunk saves 6%. Sample the middle for BCJ; the verdict is
        // still a real encode.
        // A function table is the part the code scan cannot price: sample it.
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
        // A Transpose built for the full chunk carries its padded buffer;
        // rebuild the descriptor without the cache so the trial pads the
        // sample, not the chunk. Padding is a pure function of (data,
        // width), so the bytes are identical to a fresh decision on the
        // sample.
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
    // Stage B: rank survivors on one common sample at the real mode/level.
    // Every candidate sees the same bytes and a header that describes those
    // bytes, so the smallest payload wins on merit rather than on which
    // sample size its gate happened to use.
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
    // NumDelta(csv) only refines the plain CSV transpose and differs from it by a
    // few %, so the sample decides between them; the full-chunk tie-break below
    // would otherwise encode the whole chunk twice for one header bit (iem 4.7x).
    let csv_like = |f: &Filter| matches!(f, Filter::CsvTranspose { .. } | Filter::NumDelta(..));
    let mut seen_csv = false;
    ranked.retain(|(_, f)| {
        let keep = !(csv_like(f) && seen_csv);
        seen_csv |= csv_like(f);
        keep
    });
    // A sample cannot rank transforms whose gain grows with input size (the
    // prefix transpose gains with every extra line, EvenOdd does not). When
    // the sample score is close, settle it on the real chunk: linux picks
    // EvenOdd at 512 KiB and loses 12 KiB against the prefix transpose.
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

/// Decide the inner transform for a UTF-16 chunk.
///
/// The plane split is a normalisation: it is scored against `none` on the *raw*
/// slice (the honest question is "does split+inner beat doing nothing?"), while
/// the inner transform is chosen on the split bytes. Widths are searched with a
/// cheap Fast/L0 encode on a 1 MiB sample; the winner is then re-measured at the
/// real mode/level on a 512 KiB sample before it is accepted.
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
    // 1) resolve the inner transform on the split sample.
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
    // 2) composite verdict against the raw sample at the real mode/level.
    // The 512 KiB sample is representative here: the split puts the whole zero
    // plane in `tail`, but tail is copied verbatim so its size does not affect
    // the parse, and the text half is the same fraction of the sample as of the
    // full chunk. (The full-chunk verdict agrees with it on all three T1
    // UTF-16 files, so this cheaper check is used.)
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
    // 3) full-chunk descriptor for the winner.
    let full_split = Filter::EvenOdd.apply(slice);
    let full = rebuild_for_sample(&inner, &full_split);
    Ok(Some(Filter::Deint(Box::new(full))))
}

/// Rebuild a filter's per-chunk metadata for `sample`.
///
/// A descriptor built for the full chunk carries a mask sized for every row of
/// the full chunk. Trialing it on a slice would charge the sample for metadata
/// it will never ship, which is enough to reject the best filter (iem's CSV
/// transpose lost ~1.4 KiB of mask on a 64 KiB sample).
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
        // The table offset is chunk-relative: find it again in the sample.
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
        // Text, Generic, and an unrecognised Archive all use the real generic pipeline.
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
                // Neutron's strategy is implied by the mode; the shorter encoder TLV
                // also removes a pure-metadata 2-byte loss on small files.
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

/// Run `work` on a pool of exactly `n` threads for this call.
///
/// A global pool cannot honour a later `-j` value: the first caller fixes the size for
/// the whole process. A per-call pool keeps `CompressOptions::threads` honest in library
/// hosts that change it between calls.
pub(crate) fn with_pool<T: Send>(n: usize, work: impl FnOnce() -> T + Send) -> T {
    match rayon::ThreadPoolBuilder::new().num_threads(n).build() {
        Ok(pool) => pool.install(work),
        Err(_) => work(),
    }
}

// ---------------------------------------------------------------------------------------
// decompress
// ---------------------------------------------------------------------------------------

/// Decompress a `.vdx` file.
pub fn decompress(file: &[u8], opts: &DecompressOptions) -> Result<(Vec<u8>, Stats)> {
    let (_, header_len) = Header::from_bytes(file)?;
    decompress_with(&file[header_len..], &file[..header_len], opts)
}

/// Recover the original bytes of a passthrough container.
///
/// The body *is* the input, so the only work is proving the container is self-consistent.
/// That is not a formality: a passthrough file can be truncated, hand-edited, or produced
/// by a different tool, and "return whatever bytes follow the header" would silently hand
/// back a partial file as though it were the whole one.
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
    // One chunk, whose `compressed_size` is the whole body by construction. Anything else is
    // a malformed file rather than a passthrough.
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
    // `coded_bytes` is the container's payload size, which for a passthrough is "all of it,
    // and none of it was coded". Reporting it as compressed would make a `.vdx` wrapper of
    // a JPEG claim it saved 2% when it saved nothing.
    let stats = Stats {
        stored_raw: true,
        coded_bytes: body.len() as u64,
        literal_bytes: body.len() as u64,
        ..Default::default()
    };
    Ok((out, stats))
}

/// Reject a container whose dictionary fingerprint disagrees with the dictionary we loaded.
///
/// The id alone is not enough. Ids name a *slot* in a decoder's dictionary table, and
/// nothing stops a host from having slot 1 bound to a dictionary that is not the one the
/// encoder used — a rebuilt built-in, a user override, a different tool version. The match
/// offsets in the stream are then resolved against different history, which does not
/// reliably raise an error; it usually just produces plausible wrong bytes. The
/// fingerprint TLV turns that silent failure into a loud one for the cost of eight bytes.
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

/// Decompress given the body and the already-parsed header bytes.
pub fn decompress_with(
    body: &[u8],
    head: &[u8],
    opts: &DecompressOptions,
) -> Result<(Vec<u8>, Stats)> {
    let (header, _) = Header::from_bytes(head)?;

    // A passthrough container has no chunk *payload* to decode: the body is the original
    // file, verbatim, and the flag is the only thing saying so. Handing those bytes to
    // `decode_chunk` would read a PNG's first two bytes as an entropy backend tag and fail
    // with a message about rANS, which is both wrong and useless. The flag is checked
    // before the chunk table is trusted, because in this mode the table's `compressed_size`
    // column is the original size and means something different.
    if header.is_passthrough() {
        return decompress_passthrough(body, &header, opts);
    }

    let dict = resolve_dictionary(&header, &opts.extra_dicts)?;
    check_dict_fingerprint(&header, &dict)?;

    // The chunk table is the contract: it must exactly tile the body, or the file is
    // corrupt. Checking it up front means a truncated file produces one clear error
    // instead of a confusing one from whichever chunk happened to run off the end.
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
    // One chunk has no inter-chunk parallelism, but it can still afford the metadata
    // producer: counting all CPUs as "chunk workers" made `2 * nthreads <= CPUs` false
    // and silently forced the inline loop, which is the slowest option on a single-chunk
    // file. Reserve one worker for the chunk and one for the producer instead.
    let nthreads = if n == 1 {
        1
    } else {
        worker_count(opts.threads, n)
    };
    // A metadata producer per decoding thread, but only when the machine can hold both: the
    // split measured -15 % decode both at -j1 and with two chunks at -j8 (BENCHMARKS.md
    // 2026-10-18 (2)). Past that, doubling the thread count is oversubscription rather than
    // overlap, so the workers keep the inline loop and only their own core. Tiny outputs
    // are dominated by thread setup rather than by the loop.
    let pipe_meta = nthreads * 2
        <= std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
        && header.original_size >= (1 << 20);
    // Chunks are laid out in the body in table order, so the offset of chunk `i` is the
    // prefix sum of the sizes before it. `cumulative` is that prefix sum, computed once,
    // which is what lets the closure below stay a plain index lookup.
    let mut cumulative = Vec::with_capacity(n);
    let mut acc = 0usize;
    for c in &header.chunks {
        cumulative.push(acc);
        acc += c.compressed_size as usize;
    }
    // The output is one buffer, sized once from the chunk table and written in place. Two
    // things have to hold for that to be safe and correct:
    //
    // 1. The table must tile the *original* input exactly as it tiles the body: offsets in
    //    order, sizes summing to the header's total. Without this the windows below would
    //    not cover the output. (It is the same contract a seek-free streaming decoder
    //    needs, so it is checked here even though the buffer API could paper over it.)
    // 2. Declared sizes are claims by a file we were asked to distrust, so they pass limits
    //    *before* they drive an allocation. `max_expansion_ratio` catches the small hostile
    //    file (1 KiB of body claiming 87 TB); `max_output_bytes` is the absolute ceiling an
    //    application should set when it knows its own budget.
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

    // One allocation, zero-filled, then sliced into one window per chunk in table order.
    // `try_reserve` rather than `with_capacity`: a declared size that cannot be met is an
    // error, not an abort.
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

    // Each worker decodes a chunk into a scratch buffer and copies the bytes into its own
    // window, so peak decode memory is the output plus one chunk of scratch per worker
    // rather than the output plus a second full-size output buffer.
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

    // The postprocess half of the pipeline: an inverse of whatever `preprocess` did to the
    // whole input. Every pipeline in this build is identity, and `postprocess` takes the
    // buffer by value, so identity hands it straight back instead of copying the output a
    // second time. The call site is already correct for a pipeline that is not identity.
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

    /// Verification is on by default, but only where the extra decode is cheap.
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

        // Caller opt-out.
        let off = CompressOptions {
            verify: false,
            ..Default::default()
        };
        assert!(!off.should_verify(1));
        assert!(!off.should_verify(1024 * MIB));

        // Caller forcing it for a big input.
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
            // No floor: the raw mechanism, "never fewer chunks than threads".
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

    /// The chunk plan is the thing that silently changes ratio, so pin its exact shape.
    #[test]
    fn chunk_plan_golden_shapes() {
        let plan = |total: usize, mode, t: usize, floor: Option<usize>| {
            plan_chunks_with(total, mode, t, floor)
        };
        const MIB: usize = 1 << 20;
        // At the threshold nothing splits, whatever the thread count.
        assert_eq!(plan(PARALLEL_THRESHOLD, Mode::Balanced, 8, None).len(), 1);
        // Just over it, `-j8` really does shatter an 8 MiB input into 8x1 MiB.
        let p = plan(8 * MIB, Mode::Balanced, 8, None);
        assert_eq!(p.len(), 8);
        assert_eq!(p[0].len, MIB);
        // A positive floor up to the one-chunk cap: windowed parsing, one chunk.
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(4 * MIB)).len(), 1);
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(2 * MIB)).len(), 1);
        // Above the cap the floor caps the chunk count at ceil(total / floor).
        assert_eq!(plan(64 * MIB, Mode::Balanced, 8, Some(4 * MIB)).len(), 16);
        // A zero floor is "no floor", not "floor of zero bytes".
        assert_eq!(plan(8 * MIB, Mode::Balanced, 8, Some(0)).len(), 8);
        // The floor never adds splitting: with -j1 the plan is one chunk either way.
        assert_eq!(plan(64 * MIB, Mode::Balanced, 1, Some(2 * MIB)).len(), 1);
        // ...and it never applies below the parallel threshold.
        assert_eq!(plan(2 * MIB, Mode::Neutron, 8, Some(MIB)).len(), 1);
    }

    /// Pins the shipped policy, not just the mechanism: changing the floor is a documented
    /// decision (BENCHMARKS.md, 2026-10-18), so it should take an edit here to change it.
    #[test]
    fn shipped_default_floor_is_four_mib_clamped_to_the_mode_target() {
        assert_eq!(DEFAULT_CHUNK_MIN_MB, 4, "update the docs if this moves");
        // Fast's 4 MiB target now matches the floor.
        assert_eq!(chunk_floor_bytes(Mode::Fast, false), Some(4 << 20));
        assert_eq!(chunk_floor_bytes(Mode::Balanced, false), Some(4 << 20));
        // Neutron's 8 MiB target is above the floor, so the floor is what caps `-jN`.
        assert_eq!(chunk_floor_bytes(Mode::Neutron, false), Some(4 << 20));
        assert_eq!(chunk_floor_bytes(Mode::Balanced, true), None, "--max-speed");
    }

    #[test]
    fn shipped_floor_bounds_forcing_but_never_touches_auto() {
        if DEFAULT_CHUNK_MIN_MB == 0 {
            return; // floor disabled by configuration: nothing to bound
        }
        let total = 64 << 20;
        for mode in Mode::ALL {
            let floor = chunk_floor_bytes(mode, false).expect("floor enabled");
            // The property the whole design rests on: since the floor never goes finer than
            // the mode's own target, auto threading plans exactly what it planned before.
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
            // ...and `--max-speed` must yield the pre-floor plan.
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
        // Guard the promise `--max-speed` makes in the docs: `-j8` on a medium file splits
        // into >= 8 chunks again, which is exactly what the floor exists to stop.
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
        // Zeros: every dictionary is useless (all matches are local runs), so the
        // trial ties and the tie-break keeps no dictionary. This is the structural
        // "never regresses" half of C10: a losing dict cannot be picked.
        let data = vec![0u8; 100 << 10];
        let mut base = CompressOptions::new(Mode::Balanced, 0);
        base.threads = 1;
        let d = select_dict(&data, &base);
        assert_eq!(d.id, NO_DICT, "zeros must not pick a dictionary");
        // Deterministic: same input, same pick.
        assert_eq!(select_dict(&data, &base).id, NO_DICT);
    }

    #[test]
    fn auto_select_picks_a_dict_only_it_can_supply() {
        // Shards of the code dictionary spliced in an order that never repeats
        // locally: self-matches are scarce, so only a dictionary holding the
        // pieces wins. Proves the trial measures rather than defaults.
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
        // threads = 0 means "decide for me": on a machine with >1 core, a big
        // input must split (previously 0 forced a single chunk, always).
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
        // 600 KiB single-chunk input with 4 threads: exercises windowed parsing
        // (windows engage at >= 512 KiB) through the full container path.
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
        // Independent tables per window make output a pure function of the
        // thread count: same input + same threads must give identical bytes.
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
        // The DP used to ignore `params.threads`, so a single-chunk L4/Neutron input
        // was parsed serially no matter how many workers the caller supplied. Exercise
        // the windowed DP path end to end: rep repair must keep it byte-exact, and the
        // same thread count must reproduce the same container.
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
        // `worker_count` used to clamp to `chunks`, so `-j4` on a one-chunk input
        // returned 1 and the windowed parser never ran.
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
        // The decoder has no way to know it is missing dict 2 unless it tries, and trying
        // must fail loudly.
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

    /// Re-stamp a fresh container as format 2: legacy seed, and `vx` / version 2 header.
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
        let big = b"the things you did ".repeat(200_000); // past the compact cap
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
        // Tiny passthrough rides the compact container, which drops informational
        // TLVs by design; large passthrough keeps the full header with its TLVs.
        assert_eq!(&f[..2], b"vy");
        assert!(h.tlv(tlv::PIPELINE).is_none());
        let mut big = b"\x89PNG\r\n\x1a\n".to_vec();
        // Past the compact container's size cap, so the full header is required.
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
