//! `implode` — the Implode Engine command line interface.
//!
//! Four subcommands, one flag vocabulary:
//!
//! ```text
//! implode compress   <in> [-o out.vdx] [--mode fast|balanced|neutron] [--level N]
//!                    [--lossy] [--quality Q] [--dict text|prose|path.dict] [--threads N] [-v]
//! implode decompress <in.vdx> [-o out] [--threads N] [-v]
//! implode bench     [--corpus dir] [--modes ...] [--level N] [--markdown f] [--csv f]
//! implode dict-train <corpus...> -o out.dict [--size N] [--max-ngram N] [--min-docs N]
//! ```
//!
//! Design notes that are not obvious from `--help`:
//!
//! * `--level` (0..=9) sits *on top of* `--mode`, not instead of it. A mode is a complete
//!   encoder configuration; the level dials effort within it. That is how `implode bench`
//!   sweeps without needing a combinatorial mode list.
//! * Compression **verifies by default**. The engine re-decodes what it just encoded and
//!   compares, and refuses to write a file that does not round-trip. `--no-verify` exists
//!   for measuring compress-only cost; see `DECISIONS.md`.
//! * `-v` always prints the routing decision *and its reason*, because "compressed
//!   0.2%" on a JPEG needs an explanation attached to it.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand, ValueEnum};

use implode_core::bench::{self, BenchConfig, Tools};
use implode_core::dict::{self, Dictionary, TrainConfig, NO_DICT};
use implode_core::format::LossyParams;
use implode_core::parallel::{self, CompressOptions, DecompressOptions};
use implode_core::{ContentType, Mode};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("implode: {e}");
            // Walk the source chain so the user sees *which* file failed.
            for (i, src) in e.chain().enumerate() {
                eprintln!("{}caused by: {src}", "  ".repeat(i + 1));
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.cmd {
        Cmd::Compress(a) => cmd_compress(a),
        Cmd::Decompress(a) => cmd_decompress(a),
        Cmd::Bench(a) => cmd_bench(a),
        Cmd::DictTrain(a) => cmd_dict_train(a),
    }
}

// ---------------------------------------------------------------------------------------
// argument definitions
// ---------------------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "implode",
    version,
    about = "Implode Engine: a general purpose data compressor (.vdx)",
    long_about = "Implode Engine — compress, decompress and benchmark data using the .vdx container.\n\n\
                  Three modes: fast (speed), balanced (default) and neutron (long-range, repetitive, dict-assisted)."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compress a file into a .vdx container.
    Compress(CompressArgs),
    /// Decompress a .vdx container.
    Decompress(DecompressArgs),
    /// Compare the engine against zstd and xz on a corpus.
    Bench(BenchArgs),
    /// Train a dictionary from a corpus.
    DictTrain(DictTrainArgs),
}

/// `--mode` as a flag value, spelled either way.
#[derive(Copy, Clone, PartialEq, Eq, Debug, ValueEnum)]
enum ModeArg {
    Fast,
    Balanced,
    Neutron,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Mode {
        match m {
            ModeArg::Fast => Mode::Fast,
            ModeArg::Balanced => Mode::Balanced,
            ModeArg::Neutron => Mode::Neutron,
        }
    }
}

#[derive(Args)]
struct CompressArgs {
    /// Input file. `-` means stdin.
    input: String,
    /// Output file. Defaults to <input>.vdx.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Encoder mode.
    #[arg(short, long, value_enum, default_value_t = ModeArg::Balanced)]
    mode: ModeArg,
    /// Effort within the mode, 0..=9. 0 means the mode default (Fast/Balanced 0,
    /// Neutron 2 — the ratio/time knee; pass an explicit 1 to force Neutron L1).
    #[arg(short = 'l', long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=9))]
    level: u8,
    /// Allow lossy compression. v0.1 stores the parameters but is lossless end to end.
    #[arg(long)]
    lossy: bool,
    /// Lossy quality, 1..=100. Implies --lossy.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=100))]
    quality: Option<u8>,
    /// Dictionary: `none` (default, pinned bench), `auto` (trial-select), `text`, `prose`, `code`, `rust`, or a path to a .dict file.
    #[arg(long, default_value = "none")]
    dict: String,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Skip the round-trip verification pass.
    #[arg(long)]
    no_verify: bool,
    /// Ignore the chunk-size floor: `-jN` splits the input into at least N chunks again,
    /// whatever that costs in ratio (logs lose ~13 % at -j8). Decoding is parallel either
    /// way, so this trades size for encode time only. See `docs/BENCH.md`.
    #[arg(long)]
    max_speed: bool,
    /// Print the routing decision, statistics and timings.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Args)]
struct DecompressArgs {
    /// Input .vdx file.
    input: String,
    /// Output file. Defaults to the input with `.vdx` removed.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Print timings and statistics.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Args)]
struct BenchArgs {
    /// Corpus directory, one subdirectory per corpus.
    #[arg(long, default_value = "corpus")]
    corpus: PathBuf,
    /// Also write a markdown table here.
    #[arg(long)]
    markdown: Option<PathBuf>,
    /// Also write CSV here.
    #[arg(long)]
    csv: Option<PathBuf>,
    /// Only run these modes (repeatable). Default: all three.
    #[arg(long, value_enum)]
    modes: Vec<ModeArg>,
    /// Effort within each mode, 0..=9.
    #[arg(short = 'l', long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=9))]
    level: u8,
    /// `zstd` levels to try, comma separated.
    #[arg(long, value_delimiter = ',', default_value = "1,3,9,12,19")]
    zstd_levels: Vec<u32>,
    /// `xz` presets to try, comma separated.
    #[arg(long, value_delimiter = ',', default_value = "-6,-9,-9e")]
    xz_presets: Vec<String>,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Do not measure decompression.
    #[arg(long)]
    no_decode: bool,
    /// Also measure each mode with the built-in dictionaries.
    #[arg(long)]
    dicts: bool,
}

#[derive(Args)]
struct DictTrainArgs {
    /// Corpus files. Each file is one "document" for `min_docs` purposes.
    #[arg(required = true)]
    corpus: Vec<PathBuf>,
    /// Output dictionary file.
    #[arg(short, long)]
    output: PathBuf,
    /// Target dictionary size in bytes.
    #[arg(long, default_value_t = 64 * 1024)]
    size: usize,
    /// Shortest n-gram considered.
    #[arg(long, default_value_t = 4)]
    min_ngram: usize,
    /// Longest n-gram considered.
    #[arg(long, default_value_t = 48)]
    max_ngram: usize,
    /// How many documents an n-gram must appear in.
    #[arg(long, default_value_t = 2)]
    min_docs: u32,
    /// Id to record in the dictionary file.
    #[arg(long, default_value_t = 0)]
    id: u32,
    /// Write the bare payload instead of a `VDXD` container file.
    ///
    /// A `VDXD` file is the *portable* form: it carries the id, the fingerprint and the
    /// corpus size, so it can be handed to another machine and checked on arrival. The two
    /// dictionaries compiled into `implode-core` are stored the other way, as bare
    /// payloads, because `include_bytes!` has to yield exactly the bytes the match finder
    /// prepends — wrapping them would put 34 bytes of header in front of the patterns.
    #[arg(long)]
    raw: bool,
}

// ---------------------------------------------------------------------------------------
// commands
// ---------------------------------------------------------------------------------------

fn cmd_compress(a: CompressArgs) -> anyhow::Result<()> {
    let (data, input_name) = read_input(&a.input)?;

    // Level 0 is the mode default: Fast/Balanced stay at 0, Neutron uses 2 (the
    // ratio/time knee — L0→L2 takes ~half the L0→L9 prize for ~1/3 of the max time;
    // post-L2 gains are <250 B/level on text). Documented on the --level flag.
    let level = match (a.mode, a.level) {
        (ModeArg::Neutron, 0) => 2,
        _ => a.level,
    };
    let mut opts = CompressOptions::new(a.mode.into(), level);
    opts.threads = a.threads;
    opts.verify = !a.no_verify;
    opts.max_speed = a.max_speed;
    opts.name = input_name.clone();

    // `--dict auto` measures instead of assuming (see `select_dict`): the trial
    // runs up front so the printed ratio already reflects the pick.
    if a.dict.eq_ignore_ascii_case("auto") {
        opts.dict = parallel::select_dict(&data, &opts);
        println!("  dict         : auto -> id {}", opts.dict.id);
    } else if a.dict.eq_ignore_ascii_case("none") {
        // Explicit opt-out: empty dict and no auto-selection.
        opts.auto_dict = false;
        opts.dict = load_dict(&a.dict)?;
    } else {
        opts.dict = load_dict(&a.dict)?;
    }

    let lossy = if a.lossy || a.quality.is_some() {
        Some(LossyParams {
            quality: a.quality.unwrap_or(75),
            ..Default::default()
        })
    } else {
        None
    };

    opts.lossy = lossy;

    let out_path = a
        .output
        .clone()
        .unwrap_or_else(|| PathBuf::from(format!("{input_name}.vdx")));

    let t = std::time::Instant::now();
    let (file, rep) = parallel::compress(&data, &opts)?;
    let ms = t.elapsed().as_micros() as u64;

    write_file(&out_path, &file)?;

    // Machine-readable in-process telemetry for the benchmark harness (docs/BENCH.md):
    // `comp_us` excludes process start, input read and output write, so it isolates the
    // encoder from the spawn cost that `scripts/bench.ps1` measures for zstd and xz.
    if trace_enabled() {
        eprintln!(
            "IMPLODE_TRACE comp_us={ms} in={} out={} chunks={} threads={} verified={}",
            data.len(),
            file.len(),
            rep.chunks,
            rep.threads,
            u8::from(rep.verified)
        );
    }

    println!(
        "{} -> {}  ({:.1}% of original, {} bytes saved, {:.1} MB/s)",
        input_name,
        out_path.display(),
        rep.ratio() * 100.0,
        rep.saved(),
        (data.len() as f64 / (1 << 20) as f64) / (ms as f64 / 1e6),
    );
    if rep.verified {
        println!("round-trip verified");
    }
    if a.verbose {
        print_report(&rep, &data, ms, a.threads);
    }
    Ok(())
}

fn cmd_decompress(a: DecompressArgs) -> anyhow::Result<()> {
    let (file, name) = read_input(&a.input)?;
    let out_path = a.output.clone().unwrap_or_else(|| default_out_name(&a.input));

    let t = std::time::Instant::now();
    let (data, stats) = parallel::decompress(
        &file,
        &DecompressOptions { threads: a.threads, ..Default::default() },
    )?;
    let us = t.elapsed().as_micros() as u64;

    write_file(&out_path, &data)?;

    let (header, _) = implode_core::Header::from_bytes(&file)?;
    if trace_enabled() {
        eprintln!(
            "IMPLODE_TRACE dec_us={us} out={} chunks={} threads={}",
            data.len(),
            header.chunks.len(),
            a.threads
        );
    }
    println!(
        "{} -> {}  ({} bytes, {:.1} MB/s decode)",
        name,
        out_path.display(),
        data.len(),
        (data.len() as f64 / (1 << 20) as f64) / (us as f64 / 1e6)
    );
    if a.verbose {
        println!("  content   : {}", header.content_type.as_str());
        println!("  mode      : {}", header.mode.as_str());
        println!("  chunks    : {}", header.chunks.len());
        println!("  header    : {} bytes", file.len() - header.compressed_size as usize);
        println!("  flags     : {:#010b}", header.flags);
        if let Some(p) = header.tlv(implode_core::format::tlv::PIPELINE) {
            println!("  pipeline  : {}", String::from_utf8_lossy(p));
        }
        if header.dict_id != 0 {
            println!("  dict      : {}", header.dict_id);
        }
        print_stats(&stats);
        println!("  decode    : {}", fmt_us(us));
    }
    Ok(())
}

fn cmd_bench(a: BenchArgs) -> anyhow::Result<()> {
    let root = std::env::current_dir()?;
    let tools = Tools::discover(&root);
    println!("competitors: {}", tools.versions());
    if tools.zstd.is_none() {
        println!("note: zstd not found — engine-only run");
    }
    if tools.xz.is_none() {
        println!("note: xz not found — engine-only run");
    }

    let corpora = bench::standard_corpora(&a.corpus);
    if corpora.is_empty() {
        anyhow::bail!("no corpora found under {}. Build them first (see README).", a.corpus.display());
    }
    println!("corpora: {}", corpora.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", "));

    let mut dicts = Vec::new();
    if a.dicts {
        dicts.push(Dictionary::builtin(dict::DICT_TEXT));
        dicts.push(Dictionary::builtin(dict::DICT_PROSE));
        dicts.push(Dictionary::builtin(dict::DICT_CODE));
        dicts.push(Dictionary::builtin(dict::DICT_RUST));
    }

    let cfg = BenchConfig {
        modes: a.modes.iter().map(|m| Mode::from(*m)).collect(),
        level: a.level,
        zstd_levels: a.zstd_levels,
        xz_presets: a.xz_presets,
        measure_decode: !a.no_decode,
        threads: a.threads,
        verify: true,
        dicts,
        as_name: None,
    };

    let results = bench::run(&corpora, &tools, &cfg)?;

    for case in &results {
        println!("\n=== {} ({} bytes) ===", case.corpus, case.rows.first().map(|r| r.original).unwrap_or(0));
        println!("{:<20} {:>12} {:>8} {:>12}", "tool", "bytes", "ratio", "compress");
        for r in &case.rows {
            println!(
                "{:<20} {:>12} {:>8.4} {:>12}",
                r.tool,
                r.compressed,
                r.ratio(),
                fmt_us(r.compress_us)
            );
        }
        if let Some(b) = case.best_ratio() {
            println!("  best ratio: {} at {:.4}", b.tool, b.ratio());
        }
        if let Some(b) = case.best_speed() {
            println!("  fastest   : {} at {}", b.tool, fmt_us(b.compress_us));
        }
    }

    if let Some(p) = &a.markdown {
        bench::write_out(p, &bench::to_markdown(&results, &tools))?;
        println!("\nwrote {}", p.display());
    }
    if let Some(p) = &a.csv {
        bench::write_out(p, &bench::to_csv(&results))?;
        println!("wrote {}", p.display());
    }
    Ok(())
}

fn cmd_dict_train(a: DictTrainArgs) -> anyhow::Result<()> {
    let mut corpus: Vec<Vec<u8>> = Vec::with_capacity(a.corpus.len());
    for p in &a.corpus {
        corpus.push(std::fs::read(p).map_err(|e| io(p.display(), e))?);
    }
    let cfg = TrainConfig {
        target_size: a.size,
        min_ngram: a.min_ngram.max(2),
        max_ngram: a.max_ngram.max(a.min_ngram.max(2)),
        min_docs: a.min_docs,
        ..Default::default()
    };
    let rep = dict::train(&corpus, cfg);
    if let Some(why) = rep.relaxed {
        eprintln!("note: {why}");
    }
    let d = Dictionary {
        id: a.id,
        fingerprint: implode_core::checksum::xxh64(&rep.payload),
        payload: rep.payload,
        corpus_bytes: rep.corpus_bytes,
    };
    let bytes = if a.raw { d.payload.clone() } else { d.to_file_bytes() };
    std::fs::write(&a.output, bytes).map_err(|e| io(a.output.display(), e))?;
    println!(
        "trained {} -> {} ({} bytes{} from {} bytes of corpus, {} n-grams examined, {} selected)",
        a.corpus.len(),
        a.output.display(),
        d.payload.len(),
        if a.raw { " raw" } else { "" },
        rep.corpus_bytes,
        rep.candidates,
        rep.selected
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------

/// `IMPLODE_TRACE=1` emits one machine-readable telemetry line on stderr per run, so the
/// benchmark harness can separate in-process work from process spawn and file I/O.
///
/// Off by default, and always on stderr: a piped `implode compress -` stays parseable.
fn trace_enabled() -> bool {
    std::env::var_os("IMPLODE_TRACE").is_some_and(|v| v != "0")
}

/// Tag an [`std::io::Error`] with the path that produced it, as an `anyhow::Error`.
///
/// Goes through [`implode_core::io_err`] rather than string formatting so the underlying
/// `io::Error` stays in the source chain and `anyhow`'s backtrace sees a real cause.
fn io(path: impl std::fmt::Display, e: std::io::Error) -> anyhow::Error {
    anyhow::Error::new(implode_core::io_err(path.to_string(), e))
}

fn read_input(path: &str) -> anyhow::Result<(Vec<u8>, String)> {
    if path == "-" {
        use std::io::Read;
        let mut v = Vec::new();
        std::io::stdin().read_to_end(&mut v)?;
        return Ok((v, "<stdin>".to_string()));
    }
    let d = std::fs::read(path).map_err(|e| io(path, e))?;
    Ok((d, path.to_string()))
}

fn write_file(path: &Path, data: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
        }
    }
    std::fs::write(path, data).map_err(|e| io(path.display(), e))?;
    Ok(())
}

fn default_out_name(input: &str) -> PathBuf {
    let p = Path::new(input);
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "out".into());
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(stem),
        _ => PathBuf::from(stem),
    }
}

/// Resolve `--dict` into a [`Dictionary`].
fn load_dict(spec: &str) -> anyhow::Result<Dictionary> {
    match spec.to_ascii_lowercase().as_str() {
        "none" | "" => Ok(Dictionary::builtin(NO_DICT)),
        "text" => Ok(Dictionary::builtin(dict::DICT_TEXT)),
        "prose" => Ok(Dictionary::builtin(dict::DICT_PROSE)),
        "code" => Ok(Dictionary::builtin(dict::DICT_CODE)),
        "rust" => Ok(Dictionary::builtin(dict::DICT_RUST)),
        other => {
            let p = PathBuf::from(other);
            if !p.is_file() {
                anyhow::bail!("unknown dictionary {other:?}: want none|text|prose|code|rust|<path.dict>");
            }
            let bytes = std::fs::read(&p).map_err(|e| io(p.display(), e))?;
            // Try VDXD format first, then fall back to raw payload
            let d = Dictionary::from_file_bytes(&bytes).or_else(|_: implode_core::Error| {
                Ok::<Dictionary, implode_core::Error>(Dictionary {
                    id: 0,
                    payload: bytes.clone(),
                    fingerprint: implode_core::checksum::xxh64(&bytes),
                    corpus_bytes: 0,
                })
            })?;
            if d.is_empty() {
                anyhow::bail!("{} has an empty payload", p.display());
            }
            Ok(d)
        }
    }
}

fn print_report(rep: &implode_core::parallel::CompressReport, data: &[u8], wall_us: u64, threads: usize) {
    println!("--- implode -v ---");
    println!("  input        : {} bytes", rep.original_size);
    println!("  output       : {} bytes ({} header + {} body)", rep.file_size, rep.header_len, rep.file_size - rep.header_len);
    println!("  ratio        : {:.4} ({} bytes saved)", rep.ratio(), rep.saved());
    println!("  route        : {} [{}]", rep.route.content.as_str(), rep.route.reason);
    println!("  passthrough  : {}", rep.route.passthrough);
    println!("  chunks       : {} on {} thread(s)", rep.chunks, if threads == 0 { rep.threads } else { threads });
    println!("  compress     : {} ({:.1} MB/s wall, {:.1} MB/s engine)", fmt_us(wall_us), (data.len() as f64 / (1 << 20) as f64) / (wall_us as f64 / 1e6), rep.mb_per_sec());
    if rep.verify_us > 0 {
        println!("  verify       : {} (full decompress + compare)", fmt_us(rep.verify_us));
    }
    if rep.stats.literals + rep.stats.matches > 0 {
        print_stats(&rep.stats);
    }
    let _ = data;
}

fn print_stats(s: &implode_core::pipeline::generic::Stats) {
    let total_seqs = s.literals + s.matches;
    if total_seqs == 0 {
        return;
    }
    println!("  sequences    : {} ({} literals, {} matches)", total_seqs, s.literals, s.matches);
    println!("  rep matches  : {} ({:.1}% of matches)", s.rep_matches, pct(s.rep_matches, s.matches));
    println!("  ldm matches  : {} ({} bytes)", s.ldm_matches, s.ldm_bytes);
    println!("  literal bytes: {} ({:.1}% of input)", s.literal_bytes, pct(s.literal_bytes, s.literal_bytes + s.matched_bytes + s.ldm_bytes));
    println!("  matched bytes: {} ({:.1}% of input)", s.matched_bytes, pct(s.matched_bytes, s.literal_bytes + s.matched_bytes + s.ldm_bytes));
    let streams = s.stream_flag + s.stream_lit + s.stream_len + s.stream_off + s.stream_rep + s.stream_bits;
    if streams > 0 {
        println!("  streams      : flag={} lit={} len={} off={} rep={} bits={} tables+hdr={}",
            s.stream_flag, s.stream_lit, s.stream_len, s.stream_off, s.stream_rep, s.stream_bits,
            s.coded_bytes.saturating_sub(streams));
        let low_total: u64 = s.off_low_hist.iter().sum();
        if low_total > 0 {
            let mut top: Vec<(u64, usize)> =
                s.off_low_hist.iter().enumerate().map(|(v, &c)| (c, v)).collect();
            top.sort();
            top.reverse();
            let top4: Vec<String> =
                top.iter().take(4).map(|(c, v)| format!("{v}:{c}")).collect();
            println!("  off-low-nib  : [{}] ({} explicit offsets)", top4.join(" "), low_total);
        }
        let rep_total: u64 = s.rep_slot_hist.iter().sum();
        if rep_total > 0 {
            println!("  rep-slots    : {:?} ({} rep matches)", s.rep_slot_hist, rep_total);
        }
        if s.new_count > 0 {
            println!("  new-match    : {:.1} bytes mean over {} explicit matches",
                s.new_len_sum as f64 / s.new_count as f64, s.new_count);
        }
    }
    if s.matches > 0 {
        println!("  match length : {:.1} bytes mean, {} over 64B ({:.1}% of matches)",
            s.match_len_sum as f64 / s.matches as f64, s.match_len_over64, pct(s.match_len_over64, s.matches));
    }
    if s.stored_raw {
        println!("  note         : at least one chunk fell back to a raw store");
    }
}

fn pct(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

/// Render a microsecond duration for humans.
///
/// Three scales, because the numbers this tool prints span five orders of magnitude: a
/// fast-path compress of a small file is ~200 µs and an `xz -9e` run over a 64 MB corpus is
/// ~90 s. A single unit cannot be both readable at the bottom and honest at the top.
fn fmt_us(us: u64) -> String {
    if us < 1_000 {
        format!("{us} us")
    } else if us < 1_000_000 {
        format!("{:.2} ms", us as f64 / 1e3)
    } else {
        format!("{:.2} s", us as f64 / 1e6)
    }
}

#[allow(dead_code)]
fn content_of(c: ContentType) -> &'static str {
    c.as_str()
}
