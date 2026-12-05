//! `implode` — the Implode Engine command line interface.
//!
//! Four subcommands, one flag vocabulary:
//!
//! ```text
//! implode compress   <in> [-o out.vdx] [--mode fast|balanced|neutron|hadron|byteplane|photon-stream|photon-browse]
//!                    [--level N] [--progress] [--lossy] [--quality Q]
//!                    [--dict text|prose|path.dict] [--threads N] [-v]
//! implode decompress <in.vdx> [-o out|-] [--threads N] [--dict file] [--progress] [--max-output N] [--max-ratio R] [-v]
//! implode export-zip <in.vdx> [-o out.zip] [-f]
//! implode list       <in.vdx>
//! implode extract    <in.vdx> [entries...] [-o dir|-] [-f]
//! implode info       <in.vdx>
//! implode verify     <in.vdx> [--threads N] [--dict file]
//! implode bench      [--corpus dir] [--modes ...] [--level N] [--markdown f] [--csv f]
//! implode dict-train <corpus...> -o out.dict [--size N] [--max-ngram N] [--min-docs N]
//! ```
//!
//! Design notes that are not obvious from `--help`:
//!
//! * Product tiers: `fast`, `balanced`, `neutron` (default), `hadron` (no time budget),
//!   plus `photon-stream` and `photon-browse` for streaming/seekable output. Hadron is
//!   the max-ratio tier and targets zstd -22 and xz -9e. The decoder accepts every
//!   mode tag.
//! * `--level` (0..=9) sits *on top of* `--mode`, not instead of it. A mode is a complete
//!   encoder configuration; the level dials effort within it. That is how `implode bench`
//!   sweeps without needing a combinatorial mode list.
//! * Compression **verifies by default**. The engine re-decodes what it just encoded and
//!   compares, and refuses to write a file that does not round-trip. `--no-verify` exists
//!   for measuring compress-only cost; see `DECISIONS.md`. In the streaming path the
//!   comparison happens per chunk, before that chunk is written.
//! * Files are streamed end to end: memory is bounded by the worker count, not the input
//!   size. Output goes to `<out>.tmp` and is renamed on success, so a failed or cancelled
//!   run never leaves a file at the output path. Ctrl+C cancels cleanly (twice kills).
//! * `-v` always prints the routing decision *and its reason*, because "compressed
//!   0.2%" on a JPEG needs an explanation attached to it.

use std::io::{BufWriter, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};

mod bench_suite;
mod bundle;
mod explorer;
mod interactive;
mod mode_choice;
mod tools;

use implode_core::bench::{self, BenchConfig, Tools};
use implode_core::dict::{self, Dictionary, TrainConfig, NO_DICT};
use implode_core::format::LossyParams;
use implode_core::parallel::{self, CompressOptions};
use implode_core::stream::{Control, Progress};
use implode_core::Mode;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if std::env::args().any(|arg| arg == "--json") {
                let message = e
                    .chain()
                    .map(|src| src.to_string())
                    .collect::<Vec<_>>()
                    .join(": ");
                eprintln!(
                    "{}",
                    serde_json::to_string(&serde_json::json!({
                        "ok": false,
                        "error": message,
                    }))
                    .unwrap_or_else(|_| "{\"ok\":false}".into())
                );
            } else {
                // Walk the source chain so the user sees *which* file failed, but
                // suppress duplicate wrappers: `io` contexts often repeat the same
                // message at the top and in the cause chain.
                let mut previous = String::new();
                let mut depth = 0usize;
                for src in e.chain() {
                    let text = src.to_string();
                    if text == previous {
                        continue;
                    }
                    if depth == 0 {
                        eprintln!("implode: {text}");
                    } else {
                        eprintln!("{}caused by: {text}", "  ".repeat(depth));
                    }
                    previous = text;
                    depth += 1;
                }
            }
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<()> {
    match cli.cmd {
        Some(Cmd::Compress(a)) => cmd_compress(a),
        Some(Cmd::Cmprs(a)) => cmd_cmprs(a),
        Some(Cmd::Decompress(a)) => cmd_decompress(a),
        Some(Cmd::Recompress(a)) => cmd_recompress(a),
        Some(Cmd::Open(a)) => explorer::open(&a.input),
        Some(Cmd::ExportZip(a)) => cmd_export_zip(a),
        Some(Cmd::List(a)) => cmd_list(a),
        Some(Cmd::Extract(a)) => cmd_extract(a),
        Some(Cmd::Info(a)) => cmd_info(a),
        Some(Cmd::Verify(a)) => cmd_verify(a),
        Some(Cmd::Run(a)) => cmd_run(a),
        Some(Cmd::Bench(a)) => cmd_bench(a),
        Some(Cmd::Tools(a)) => tools::run(a),
        Some(Cmd::DictTrain(a)) => cmd_dict_train(a),
        None => interactive::run(),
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
                  Modes: fast, balanced, neutron (default), hadron (max ratio, no time budget), \
                  byteplane (binary stride-4 planes), photon-stream, photon-browse.\n\n\
                  Run `implode` with no arguments for the interactive console."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Compress a file into a .vdx container.
    Compress(CompressArgs),
    /// Compress one or more paths into a bundle.
    Cmprs(CmprsArgs),
    /// Decompress a .vdx container.
    #[command(visible_alias = "dc")]
    Decompress(DecompressArgs),
    /// Import any supported archive into a .vdx through RAM (SEC).
    #[command(visible_alias = "sec", alias = "recompress-archive")]
    Recompress(RecompressArgs),
    /// Browse an archive with a keyboard explorer.
    Open(OpenArgs),
    /// Export a bundle or preserved ZIP back to a ZIP archive.
    #[command(name = "export-zip", visible_alias = "export")]
    ExportZip(ExportZipArgs),
    /// List the files inside a bundle.
    List(ListArgs),
    /// Extract selected files from a bundle.
    Extract(ExtractArgs),
    /// Inspect a .vdx container without decompressing it.
    Info(InfoArgs),
    /// Run the built-in benchmark.
    Run(RunArgs),
    /// Verify a .vdx container by fully decompressing and checking its hash.
    Verify(VerifyArgs),
    /// Compare the engine against zstd and xz on a corpus.
    Bench(BenchArgs),
    /// Check or download the external benchmark tools (zstd, WinRAR).
    Tools(tools::ToolsArgs),
    /// Train a dictionary from a corpus.
    DictTrain(DictTrainArgs),
}

/// `--mode` as a flag value, spelled either way.
#[derive(Copy, Clone, PartialEq, Eq, Debug, ValueEnum)]
enum ModeArg {
    /// Fast: low-effort speed tier.
    Fast,
    /// Balanced: middle tier between Fast and Neutron.
    Balanced,
    /// Neutron (default): high-ratio production tier.
    Neutron,
    /// Hadron: no time budget, maximum ratio.
    #[value(alias = "max")]
    Hadron,
    /// Photon streaming profile: short independent blocks.
    #[value(name = "photon-stream")]
    PhotonStream,
    /// Photon browsing profile: seekable chunk table.
    #[value(name = "photon-browse")]
    PhotonBrowse,
    /// Byte-plane split for binary data: four independent stride-4 planes.
    #[value(name = "byteplane", alias = "plane4")]
    BytePlane4,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Mode {
        match m {
            ModeArg::Fast => Mode::Fast,
            ModeArg::Balanced => Mode::Balanced,
            ModeArg::Neutron => Mode::Neutron,
            ModeArg::Hadron => Mode::Hadron,
            ModeArg::PhotonStream => Mode::PhotonStreaming,
            ModeArg::PhotonBrowse => Mode::PhotonBrowsing,
            ModeArg::BytePlane4 => Mode::BytePlane4,
        }
    }
}

#[derive(Args)]
struct CompressArgs {
    /// Input file. `-` means stdin.
    input: String,
    /// Output file. Defaults to <input-stem>.vdx beside the input.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Encoder mode.
    #[arg(short, long, value_enum, default_value_t = ModeArg::Neutron)]
    mode: ModeArg,
    /// Effort within the mode, 0..=9. 0 means the mode default:
    /// Fast 0, Balanced 2, Neutron 2, Hadron 2, Photon 2.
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
    /// Do not store source name/mtime/mode TLVs. Useful for web assets, where the
    /// server owns the URL and metadata only makes the container larger.
    #[arg(long)]
    no_metadata: bool,
    /// Do not embed a custom dictionary payload. The decoder must already have
    /// the dictionary (for example a built-in web dictionary).
    #[arg(long)]
    external_dict: bool,
    /// Overwrite an existing output archive.
    #[arg(short = 'f', long)]
    force: bool,
    /// Print progress on stderr as chunks complete.
    #[arg(long)]
    progress: bool,
    /// Ignore the chunk-size floor: `-jN` splits the input into at least N chunks
    /// again. This is an encode/parallelism trade, not a guaranteed size change;
    /// on some inputs it helps ratio and on others it costs bytes. Decoding is
    /// parallel either way. See `docs/BENCH.md`.
    #[arg(long)]
    max_speed: bool,
    /// Opt into a decode-first layout: 2 MiB independent blocks so one file
    /// decompresses across all cores. This changes the chunk plan and therefore
    /// can help or hurt ratio depending on the input; it is never used by default.
    #[arg(long)]
    fast_decode: bool,
    /// Print the routing decision, statistics and timings.
    #[arg(short, long)]
    verbose: bool,
    /// Store the original archive bytes verbatim inside the .vdx, so extraction
    /// reproduces the archive byte-for-byte. Disables per-entry compression.
    #[arg(long)]
    preserve_container: bool,
}

#[derive(Args)]
struct CmprsArgs {
    /// Files or folders to compress. Multiple paths become one bundle.
    #[arg(required = true, num_args = 1..)]
    inputs: Vec<PathBuf>,
    /// Overwrite an existing output archive.
    #[arg(short = 'f', long)]
    force: bool,
    /// Output archive. Defaults to <name>.vdx beside the input.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Encoder mode. Defaults to an automatic trial of neutron/balanced/byteplane.
    #[arg(short, long, value_enum)]
    mode: Option<ModeArg>,
    /// Effort within the mode, 0..=9.
    #[arg(short = 'l', long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=9))]
    level: u8,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Skip the round-trip verification pass.
    #[arg(long)]
    no_verify: bool,
    /// Print progress on stderr.
    #[arg(long)]
    progress: bool,
}

#[derive(Args)]
struct OpenArgs {
    /// Archive to browse.
    input: PathBuf,
}

#[derive(Args)]
struct RunArgs {
    /// Run the benchmark.
    #[arg(long = "benchmrk", alias = "benchmark")]
    benchmrk: bool,
    /// Implode tier to measure. Defaults to Fast + Balanced; use `--mode neutron` for ratio.
    #[arg(long, value_enum, conflicts_with = "all")]
    mode: Option<ModeArg>,
    /// Measure every production tier: Fast, Balanced, and Neutron.
    #[arg(long)]
    all: bool,
}

#[derive(Args)]
struct DecompressArgs {
    /// Input .vdx file.
    input: String,
    /// Output file. Use `-` for stdout. For bundles this is the extraction
    /// directory; the default is the directory containing the archive.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Overwrite existing files when extracting.
    #[arg(short = 'f', long)]
    force: bool,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Print progress on stderr as chunks complete.
    #[arg(long)]
    progress: bool,
    /// Refuse to write more than this many bytes. 0 (the default) means no absolute cap;
    /// the expansion-ratio cap still applies.
    #[arg(long, default_value_t = 0)]
    max_output: u64,
    /// Refuse a container whose declared output is more than this multiple of its
    /// compressed size. 0 disables the check. The default is 1,000,000, which
    /// catches absurd claims without rejecting legitimate sparse/zero-heavy files;
    /// lower it when decompressing untrusted input.
    #[arg(long, default_value_t = implode_core::parallel::DEFAULT_MAX_EXPANSION_RATIO)]
    max_ratio: u32,
    /// Photon browse: decode only this byte offset of the original input.
    #[arg(long)]
    offset: Option<u64>,
    /// Photon browse: decode this many bytes (default: to EOF).
    #[arg(long)]
    length: Option<usize>,
    /// Custom dictionary file, if the archive does not embed one.
    #[arg(long, default_value = "none")]
    dict: String,
    /// Print timings and statistics.
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Args)]
struct RecompressArgs {
    /// Archive to read (.tar.gz, .zip, .7z, .rar, .zst, .xz, .bz2, .br).
    /// RAR/7z import uses WinRAR/7-Zip when installed; use --preserve-container
    /// for a byte-identical import without an external tool.
    input: PathBuf,
    /// New .vdx archive. Derived from the input when omitted; a non-.vdx path
    /// switches to archive-to-archive SEC mode.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Codec for an explicit non-.vdx output; ignored when importing into .vdx.
    #[arg(short = 'c', long, default_value = "auto")]
    codec: String,
    /// Codec-specific compression level.
    #[arg(short = 'l', long)]
    level: Option<i32>,
    /// RAM budget for the buffer pool, in MiB.
    #[arg(long, default_value_t = 64.0)]
    pool_mb: f64,
    /// Size of each RAM buffer, in KiB.
    #[arg(long, default_value_t = 1024)]
    chunk_kb: usize,
    /// Compress to a counting sink and write nothing.
    #[arg(long)]
    dry_run: bool,
    /// Read the output back and verify CRCs.
    #[arg(long)]
    verify: bool,
    /// Overwrite an existing output.
    #[arg(short = 'f', long)]
    force: bool,
    /// Emit machine-readable JSON.
    #[arg(long)]
    json: bool,
    /// Only print errors.
    #[arg(short = 'q', long)]
    quiet: bool,
    /// Force the progress line on.
    #[arg(long, conflicts_with = "no_progress")]
    progress: bool,
    /// Disable the progress line.
    #[arg(long, conflicts_with = "progress")]
    no_progress: bool,
    /// Store the original archive bytes verbatim inside the .vdx, so extraction
    /// reproduces the archive byte-for-byte. Disables per-entry compression.
    #[arg(long)]
    preserve_container: bool,
}

#[derive(Args)]
struct ExportZipArgs {
    /// Input .vdx containing a bundle, or a preserved ZIP archive.
    input: PathBuf,
    /// Output ZIP. Defaults to the input with a .zip extension.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Overwrite an existing output.
    #[arg(short = 'f', long)]
    force: bool,
    /// Custom dictionary file, if the archive does not embed one.
    #[arg(long, default_value = "none")]
    dict: String,
}

#[derive(Args)]
struct ListArgs {
    /// Input .vdx file.
    input: PathBuf,
    /// Custom dictionary file, if the archive does not embed one.
    #[arg(long, default_value = "none")]
    dict: String,
}

#[derive(Args)]
struct ExtractArgs {
    /// Input .vdx file.
    input: PathBuf,
    /// Bundle entries to extract. Omit to extract everything.
    entries: Vec<String>,
    /// Destination directory. Use `-` with one selected file to write it to stdout.
    #[arg(short, long)]
    output: Option<PathBuf>,
    /// Overwrite existing files.
    #[arg(short = 'f', long)]
    force: bool,
    /// Custom dictionary file, if the archive does not embed one.
    #[arg(long, default_value = "none")]
    dict: String,
}

#[derive(Args)]
struct InfoArgs {
    /// Input .vdx file.
    input: PathBuf,
}

#[derive(Args)]
struct VerifyArgs {
    /// Input .vdx file.
    input: PathBuf,
    /// Worker threads. 0 (the default) means "decide for me".
    #[arg(short = 'j', long, default_value_t = 0)]
    threads: usize,
    /// Custom dictionary file, if the archive does not embed one.
    #[arg(long, default_value = "none")]
    dict: String,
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
    /// Target dictionary size in bytes. Custom dictionaries are embedded in the
    /// archive, so values above roughly 48 KiB may not fit the container header.
    #[arg(long, default_value_t = 32 * 1024)]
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
    /// Id to record in the dictionary file. Must be 5 or higher; ids 0-4 are reserved.
    #[arg(long, default_value_t = 100)]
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

fn is_archive_input(path: &Path) -> bool {
    if path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
    {
        return false;
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if [
        ".zip", ".zipx", ".7z", ".rar", ".gz", ".tgz", ".bz2", ".tbz", ".tbz2", ".xz", ".txz",
        ".lzma", ".zst", ".zstd", ".br", ".brotli", ".tar",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
    {
        return true;
    }
    let mut head = [0u8; 8];
    std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut head))
        .map(|n| {
            let head = &head[..n];
            head.starts_with(b"PK\x03\x04")
                || head.starts_with(b"PK\x05\x06")
                || head.starts_with(b"PK\x07\x08")
                || head.starts_with(b"Rar!\x1a\x07")
                || head.starts_with(b"7z\xbc\xaf\x27\x1c")
                || sec::codec::StreamCodec::from_magic(head).is_some()
        })
        .unwrap_or(false)
}

fn cmd_compress(a: CompressArgs) -> anyhow::Result<()> {
    let input_name = if a.input == "-" {
        "<stdin>".to_string()
    } else {
        a.input.clone()
    };
    if a.input != "-"
        && Path::new(&a.input)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
    {
        anyhow::bail!("input is already a .vdx archive; use `implode dc`, `open`, or `info`");
    }
    if a.input != "-" && Path::new(&a.input).is_dir() {
        anyhow::bail!(
            "{} is a directory; use `implode cmprs {}` to bundle folders",
            a.input,
            a.input
        );
    }
    if a.output.as_deref() == Some(Path::new("-")) {
        anyhow::bail!(
            "writing a .vdx container to stdout is not supported; use -o <file> or omit -o"
        );
    }
    if a.input != "-" {
        let input = PathBuf::from(&a.input);
        let output = a
            .output
            .clone()
            .unwrap_or_else(|| bundle::default_archive_path(std::slice::from_ref(&input)));
        if is_archive_input(&input)
            && output
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
        {
            let args = RecompressArgs {
                input,
                output: Some(output.clone()),
                codec: "auto".into(),
                level: None,
                pool_mb: 64.0,
                chunk_kb: 1024,
                dry_run: false,
                verify: true,
                force: a.force,
                json: false,
                quiet: false,
                progress: false,
                no_progress: true,
                preserve_container: a.preserve_container,
            };
            return convert_archive_to_vdx(&args, &output, Mode::from(a.mode), a.level);
        }
    }

    // Product modes: Fast, Balanced, Neutron (default), Hadron, and the two Photon
    // profiles. Each mode is a complete encoder configuration; the level dials effort.
    let mode = Mode::from(a.mode);
    // Level 0 means "the mode's default effort":
    // Fast 0, Balanced 2, Neutron 2, Hadron 2, Photon 2.
    let level = match (mode, a.level) {
        (Mode::Fast, 0) => 0,
        (Mode::Balanced, 0) => 2,
        (Mode::Neutron, 0) => 2,
        (Mode::Hadron, 0) => 2,
        (Mode::PhotonStreaming | Mode::PhotonBrowsing, 0) => 2,
        (Mode::BytePlane4, 0) => 0,
        _ => a.level,
    };
    let mut opts = CompressOptions::new(mode, level);
    opts.threads = a.threads;
    opts.verify = !a.no_verify;
    opts.max_speed = a.max_speed;
    opts.fast_decode = a.fast_decode;
    opts.embed_dict = !a.external_dict;
    opts.name = input_name.clone();
    if a.input != "-" && !a.no_metadata {
        let input_path = Path::new(&a.input);
        opts.source_name = input_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let (mtime, mode) = source_metadata(input_path);
        opts.source_mtime = mtime;
        opts.source_mode = mode;
    }

    // Open the input as a stream. A regular file reports its length, which is what lets the
    // encoder use the same chunk plan as the buffer API while streaming (byte-identical
    // output); a pipe does not, and the encoder then buffers the compressed body instead.
    // See docs/FORMAT.md, "Streaming and the header".
    let (mut reader, len): (Box<dyn Read>, Option<u64>) = if a.input == "-" {
        (Box::new(std::io::stdin()), None)
    } else {
        let f = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
        let n = f.metadata().map_err(|e| io(&a.input, e))?.len();
        (Box::new(f), Some(n))
    };

    // One peek at the head: `--dict auto` trials the first 8 KiB and the pick is printed
    // before the run, so it is read here and chained back onto the stream.
    let mut head = Vec::new();
    read_prefix(&mut reader, &mut head, parallel::DICT_TRIAL_PREFIX)?;
    // `--dict auto` measures instead of assuming (see `select_dict`): the trial
    // runs up front so the printed ratio already reflects the pick.
    if a.dict.eq_ignore_ascii_case("auto") {
        opts.dict = parallel::select_dict(&head, &opts);
        println!("  dict         : auto -> id {}", opts.dict.id);
    } else if a.dict.eq_ignore_ascii_case("none") {
        // Explicit opt-out: empty dict and no auto-selection.
        opts.auto_dict = false;
        opts.dict = load_dict(&a.dict)?;
    } else {
        opts.dict = load_dict(&a.dict)?;
    }
    let mut reader = std::io::Cursor::new(head).chain(reader);

    opts.lossy = if a.lossy || a.quality.is_some() {
        Some(LossyParams {
            quality: a.quality.unwrap_or(75),
            ..Default::default()
        })
    } else {
        None
    };

    let out_path = a.output.clone().unwrap_or_else(|| {
        if a.input == "-" {
            PathBuf::from("stdin.vdx")
        } else {
            bundle::default_archive_path(&[PathBuf::from(&a.input)])
        }
    });
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
        }
    }

    // Write to a sibling `.tmp` and rename on success: a failed or cancelled run must not
    // leave a file at the output path, and a rename on one volume is atomic.
    if out_path.exists() && !a.force {
        anyhow::bail!(
            "output already exists (use --force to overwrite): {}",
            out_path.display()
        );
    }
    let tmp = tmp_path(&out_path);
    let sink_file = std::fs::File::create(&tmp).map_err(|e| io(tmp.display(), e))?;
    let mut sink = BufWriter::with_capacity(1 << 20, sink_file);

    let mut ctl = Control::new().with_threads(a.threads);
    ctl.input_len = len;
    ctl.verify = !a.no_verify;
    if a.progress || a.verbose {
        ctl = ctl.with_progress(progress_printer());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    install_cancel_handler(cancel.clone());
    ctl = ctl.with_cancel(cancel);

    let t = std::time::Instant::now();
    let mut rep = if mode == Mode::BytePlane4 {
        // Byte-plane mode needs all four planes before it can assemble the
        // chunk table, so it uses the buffer API rather than the chunk stream.
        let mut all = Vec::new();
        if let Err(e) = reader.read_to_end(&mut all).map_err(|e| io(&input_name, e)) {
            drop(sink);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        match implode_core::parallel::compress(&all, &opts) {
            Ok((file, rep)) => {
                if let Err(e) = sink.write_all(&file) {
                    drop(sink);
                    let _ = std::fs::remove_file(&tmp);
                    return Err(io(tmp.display(), e));
                }
                rep
            }
            Err(e) => {
                drop(sink);
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
    } else {
        match implode_core::stream::compress_stream_seek(reader, &mut sink, &opts, &mut ctl) {
            Ok(rep) => rep,
            Err(e) => {
                drop(sink);
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        }
    };
    let ms = t.elapsed().as_micros() as u64;
    if let Err(e) = sink.flush() {
        drop(sink);
        let _ = std::fs::remove_file(&tmp);
        return Err(io(tmp.display(), e));
    }
    drop(sink);
    // Windows refuses a rename over a path held open by this process, hence the drop above.
    // It also refuses to replace an existing archive; the new one is complete, so an
    // explicit rerun after changing modes should replace the old file.
    if !a.no_metadata {
        preserve_compact_source_extension(&tmp, Path::new(&a.input))?;
    }
    if let Err(e) = std::fs::rename(&tmp, &out_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(out_path.display(), e));
    }
    if let Ok(metadata) = std::fs::metadata(&out_path) {
        let body = rep.file_size.saturating_sub(rep.header_len);
        rep.file_size = metadata.len() as usize;
        rep.header_len = rep.file_size.saturating_sub(body);
    }

    // Machine-readable in-process telemetry for the benchmark harness (docs/BENCH.md):
    // `comp_us` excludes process start, input read and output write, so it isolates the
    // encoder from the spawn cost that `scripts/bench.ps1` measures for zstd and xz.
    if trace_enabled() {
        eprintln!(
            "IMPLODE_TRACE comp_us={ms} in={} out={} chunks={} threads={} verified={}",
            rep.original_size,
            rep.file_size,
            rep.chunks,
            rep.threads,
            u8::from(rep.verified)
        );
    }

    println!(
        "{} -> {}  ({:.1}% of original, {}, {:.1} MB/s)",
        input_name,
        out_path.display(),
        rep.ratio() * 100.0,
        size_delta(rep.saved()),
        (rep.original_size as f64 / (1 << 20) as f64) / (ms as f64 / 1e6),
    );
    if rep.verified {
        println!("round-trip verified (per chunk)");
    }
    if a.verbose {
        print_report(&rep, ms, a.threads);
    }
    Ok(())
}

fn cmd_cmprs(a: CmprsArgs) -> anyhow::Result<()> {
    if a.inputs.len() == 1 && a.inputs[0].is_file() {
        return cmd_compress(CompressArgs {
            input: a.inputs[0].to_string_lossy().to_string(),
            output: a.output,
            mode: a.mode.unwrap_or(ModeArg::Neutron),
            level: a.level,
            lossy: false,
            quality: None,
            dict: "none".into(),
            threads: a.threads,
            no_verify: a.no_verify,
            no_metadata: false,
            external_dict: false,
            force: a.force,
            progress: a.progress,
            max_speed: false,
            fast_decode: false,
            verbose: false,
            preserve_container: false,
        });
    }

    if a.inputs.len() > 1 && a.inputs.iter().any(|path| is_archive_input(path)) {
        anyhow::bail!(
            "multiple inputs with archives are ambiguous; import archives one at a time \
             with `implode sec <archive>` or bundle them explicitly"
        );
    }
    let payload = bundle::pack(&a.inputs)?;
    let requested_mode = a.mode.map(Mode::from).unwrap_or(Mode::Neutron);
    let mode = if a.mode.is_none() {
        mode_choice::choose_bundle_mode(&payload, requested_mode)
    } else {
        requested_mode
    };
    let level = match (mode, a.level) {
        (Mode::Fast, 0) => 0,
        (Mode::Balanced, 0) => 2,
        (Mode::Neutron, 0) => 2,
        (Mode::Hadron, 0) => 2,
        (Mode::BytePlane4, 0) => 0,
        _ => a.level,
    };
    let output = a
        .output
        .unwrap_or_else(|| bundle::default_archive_path(&a.inputs));
    if output.as_os_str() == "-" {
        anyhow::bail!("writing a .vdx bundle to stdout is not supported");
    }
    if output.exists() && !a.force {
        anyhow::bail!(
            "output already exists (use --force to overwrite): {}",
            output.display()
        );
    }
    let mut opts = CompressOptions::new(mode, level);
    opts.threads = a.threads;
    opts.verify = !a.no_verify;
    opts.name = output
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "archive.vdx".into());
    let started = std::time::Instant::now();
    let (archive, report) = implode_core::parallel::compress(&payload, &opts)?;
    std::fs::write(&output, archive)?;
    println!(
        "{} -> {}  ({} mode, {} items, {:.1}% of bundle, {}, {:.2}s)",
        a.inputs
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", "),
        output.display(),
        mode.as_str(),
        bundle::list(&payload)?.len(),
        report.ratio() * 100.0,
        size_delta(report.saved()),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn cmd_run(a: RunArgs) -> anyhow::Result<()> {
    if !a.benchmrk {
        anyhow::bail!("nothing to run; use `run --benchmrk`");
    }
    let modes = if a.all {
        vec![Mode::Fast, Mode::Balanced, Mode::Neutron]
    } else {
        match a.mode {
            Some(mode) => vec![Mode::from(mode)],
            None => vec![Mode::Fast, Mode::Balanced],
        }
    };
    bench_suite::run(22, true, &modes)
}

/// Writes decoded bytes to stdout, but holds the first five bytes until it can tell
/// whether they are a bundle magic. Bundles are refused before a single byte reaches
/// the terminal, and the payload is still streamed rather than buffered.
struct BundleStdoutGuard<W: Write> {
    inner: W,
    head: [u8; 5],
    filled: usize,
    is_bundle: bool,
}

impl<W: Write> BundleStdoutGuard<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            head: [0; 5],
            filled: 0,
            is_bundle: false,
        }
    }

    fn finish(&mut self) -> std::io::Result<()> {
        if !self.is_bundle && self.filled > 0 && self.filled < 5 {
            self.inner.write_all(&self.head[..self.filled])?;
            self.filled = 0;
        }
        self.inner.flush()
    }
}

impl<W: Write> Write for BundleStdoutGuard<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.is_bundle {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "bundle cannot be written to stdout",
            ));
        }
        if self.filled < 5 {
            let take = (5 - self.filled).min(buf.len());
            self.head[self.filled..self.filled + take].copy_from_slice(&buf[..take]);
            self.filled += take;
            if self.filled == 5 && bundle::is_bundle(&self.head) {
                self.is_bundle = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "bundle cannot be written to stdout",
                ));
            }
            if self.filled < 5 {
                return Ok(buf.len());
            }
            self.inner.write_all(&self.head)?;
            self.filled = 5;
            let written = self.inner.write(&buf[take..])?;
            return Ok(take + written);
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Decoded bytes go straight to disk: a bundle is unpacked entry by entry as it streams
/// in, anything else lands in `tmp`. The first five bytes decide which.
struct ExtractSink {
    head: Vec<u8>,
    tmp: PathBuf,
    destination: PathBuf,
    selected: Vec<String>,
    force: bool,
    target: Option<ExtractTarget>,
    /// The unpacker's own error, kept whole; the stream decoder only sees an io::Error.
    failure: Option<anyhow::Error>,
}

enum ExtractTarget {
    Bundle(Box<bundle::Unpacker>),
    File(BufWriter<std::fs::File>),
}

enum Extracted {
    Bundle(Vec<String>),
    File,
}

impl ExtractSink {
    fn new(tmp: PathBuf, destination: PathBuf, selected: &[String], force: bool) -> Self {
        Self {
            head: Vec::with_capacity(5),
            tmp,
            destination,
            selected: selected.to_vec(),
            force,
            target: None,
            failure: None,
        }
    }

    fn decide(&mut self) -> anyhow::Result<()> {
        let target = if bundle::is_bundle(&self.head) {
            ExtractTarget::Bundle(Box::new(bundle::Unpacker::new(
                &self.destination,
                &self.selected,
                self.force,
            )?))
        } else {
            let file = std::fs::File::create(&self.tmp).map_err(|e| io(self.tmp.display(), e))?;
            ExtractTarget::File(BufWriter::with_capacity(1 << 20, file))
        };
        self.target = Some(target);
        let head = std::mem::take(&mut self.head);
        self.forward(&head)
    }

    fn forward(&mut self, buf: &[u8]) -> anyhow::Result<()> {
        match self.target.as_mut() {
            Some(ExtractTarget::Bundle(u)) => u.feed(buf),
            Some(ExtractTarget::File(f)) => f.write_all(buf).map_err(|e| io(self.tmp.display(), e)),
            None => unreachable!("forward before decide"),
        }
    }

    fn push(&mut self, buf: &[u8]) -> anyhow::Result<()> {
        if self.target.is_some() {
            return self.forward(buf);
        }
        let take = (5 - self.head.len()).min(buf.len());
        self.head.extend_from_slice(&buf[..take]);
        if self.head.len() == 5 {
            self.decide()?;
            self.forward(&buf[take..])?;
        }
        Ok(())
    }

    fn finish(mut self) -> anyhow::Result<Extracted> {
        if self.target.is_none() {
            self.decide()?;
        }
        match self.target.take() {
            Some(ExtractTarget::Bundle(u)) => Ok(Extracted::Bundle(u.finish()?)),
            Some(ExtractTarget::File(f)) => {
                f.into_inner()
                    .map_err(|e| io(self.tmp.display(), e.into_error()))?;
                Ok(Extracted::File)
            }
            None => unreachable!(),
        }
    }

    /// Prefer the unpacker's error over the stream's wrapped copy of it.
    fn explain(&mut self, e: implode_core::Error) -> anyhow::Error {
        self.failure.take().unwrap_or_else(|| e.into())
    }
}

impl Write for ExtractSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self.push(buf) {
            Ok(()) => Ok(buf.len()),
            Err(e) => {
                let msg = format!("{e:#}");
                self.failure = Some(e);
                Err(std::io::Error::other(msg))
            }
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn cmd_decompress(a: DecompressArgs) -> anyhow::Result<()> {
    let extra_dicts = dictionary_extra(&a.dict)?;
    let stdout_requested = a.output.as_deref() == Some(Path::new("-"));
    let mut out_path = a
        .output
        .clone()
        .unwrap_or_else(|| default_out_name(&a.input));
    if stdout_requested && a.offset.is_none() && a.length.is_none() {
        let mut ctl = Control::new().with_threads(a.threads);
        ctl.max_output_bytes = a.max_output;
        ctl.max_expansion_ratio = a.max_ratio;
        ctl.extra_dicts = extra_dicts;
        let mut guard = BundleStdoutGuard::new(std::io::stdout());
        let (result, file_len) = if a.input == "-" {
            (
                implode_core::stream::decompress_stream(
                    &mut std::io::stdin(),
                    &mut guard,
                    &mut ctl,
                ),
                None,
            )
        } else {
            let file = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
            let len = file.metadata().map_err(|e| io(&a.input, e))?.len();
            (
                implode_core::stream::decompress_stream(
                    &mut std::io::BufReader::with_capacity(1 << 20, file),
                    &mut guard,
                    &mut ctl,
                ),
                Some(len),
            )
        };
        if guard.is_bundle {
            anyhow::bail!(
                "bundles cannot be written to stdout; use `implode list` or `implode extract`"
            );
        }
        let rep = result?;
        if let Some(file_len) = file_len {
            if rep.file_size != file_len {
                anyhow::bail!(
                    "{}: container declares {} bytes but the file is {} bytes (trailing data)",
                    a.input,
                    rep.file_size,
                    file_len
                );
            }
        }
        guard.finish()?;
        eprintln!("{} -> stdout  ({} bytes)", a.input, rep.original_size);
        return Ok(());
    }

    // Regular files stream into a sibling temp file. Only the decoded payload is
    // materialised, and only when it turns out to be a bundle; a normal archive is
    // renamed into place without ever holding the whole container in memory.
    if a.input != "-" && a.offset.is_none() && a.length.is_none() {
        let input_path = Path::new(&a.input);
        let header = header_from_file(input_path);
        if a.output.is_none() {
            if let Some(header) = &header {
                if let Some(name) = source_name_from_header(header) {
                    out_path.set_file_name(name);
                } else if let Some(extension) = source_extension_from_header(header) {
                    out_path.set_extension(extension);
                }
            }
        }
        let is_byte_plane = header
            .as_ref()
            .is_some_and(|header| header.mode == Mode::BytePlane4);
        // Byte-plane containers need the chunk buffer to interleave the four planes;
        // the streaming decoder emits chunks in table order.
        if is_byte_plane {
            let bytes = std::fs::read(&a.input).map_err(|e| io(&a.input, e))?;
            if out_path.exists() && !a.force {
                anyhow::bail!(
                    "output already exists (use --force to overwrite): {}",
                    out_path.display()
                );
            }
            if let Some(parent) = out_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
                }
            }
            let t = std::time::Instant::now();
            let dopts = implode_core::parallel::DecompressOptions {
                threads: a.threads,
                verify_checksum: true,
                max_output_bytes: a.max_output,
                max_expansion_ratio: a.max_ratio,
                extra_dicts,
            };
            let (decoded, _) = implode_core::parallel::decompress(&bytes, &dopts)?;
            std::fs::write(&out_path, &decoded).map_err(|e| io(out_path.display(), e))?;
            apply_header_metadata(&out_path, &bytes);
            println!(
                "{} -> {}  ({} bytes, {:.1} MB/s)",
                a.input,
                out_path.display(),
                decoded.len(),
                (decoded.len() as f64 / (1 << 20) as f64) / t.elapsed().as_secs_f64().max(1e-9)
            );
            return Ok(());
        }
        if out_path.exists() && !a.force {
            anyhow::bail!(
                "output already exists (use --force to overwrite): {}",
                out_path.display()
            );
        }
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
            }
        }
        let tmp = tmp_path(&out_path);
        let destination = a
            .output
            .clone()
            .unwrap_or_else(|| default_extract_destination(input_path));
        let mut sink = ExtractSink::new(tmp.clone(), destination.clone(), &[], a.force);
        let mut ctl = Control::new().with_threads(a.threads);
        ctl.max_output_bytes = a.max_output;
        ctl.max_expansion_ratio = a.max_ratio;
        ctl.extra_dicts = extra_dicts.clone();
        if a.progress || a.verbose {
            ctl = ctl.with_progress(progress_printer());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        install_cancel_handler(cancel.clone());
        ctl = ctl.with_cancel(cancel);

        let started = std::time::Instant::now();
        let input_file = std::fs::File::open(input_path).map_err(|e| io(&a.input, e))?;
        let file_len = input_file.metadata().map_err(|e| io(&a.input, e))?.len();
        let mut reader = std::io::BufReader::with_capacity(1 << 20, input_file);
        let decoded = implode_core::stream::decompress_stream(&mut reader, &mut sink, &mut ctl)
            .map_err(|e| sink.explain(e))
            .and_then(|rep| {
                if rep.file_size != file_len {
                    anyhow::bail!(
                        "{}: container declares {} bytes but the file is {} bytes (trailing data)",
                        a.input,
                        rep.file_size,
                        file_len
                    );
                }
                Ok(rep)
            })
            .and_then(|rep| Ok((rep, sink.finish()?)));
        let (rep, extracted) = match decoded {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };

        if let Extracted::Bundle(written) = extracted {
            println!(
                "{} -> {}  ({} items extracted into directory, {:.2}s)",
                a.input,
                destination.display(),
                written.len(),
                started.elapsed().as_secs_f64()
            );
        } else {
            if let Err(e) = std::fs::rename(&tmp, &out_path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(io(out_path.display(), e));
            }
            if let Some(header) = &header {
                apply_header_object_metadata(&out_path, header);
            }
            println!(
                "{} -> {}  ({} bytes, {:.2}s)",
                a.input,
                out_path.display(),
                rep.original_size,
                started.elapsed().as_secs_f64()
            );
        }
        return Ok(());
    }

    // Photon browse path: only decode chunks overlapping the requested range.
    if a.offset.is_some() || a.length.is_some() {
        if a.input == "-" {
            anyhow::bail!("--offset/--length need a seekable .vdx file, not stdin");
        }
        let mut head = Vec::new();
        let mut probe = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
        read_prefix(&mut probe, &mut head, 1 << 16)?;
        let (probe_header, _) = implode_core::format::Header::from_bytes(&head)?;
        if probe_header.mode != Mode::PhotonBrowsing {
            anyhow::bail!(
                "--offset/--length require a photon-browse archive; {} is {}",
                a.input,
                probe_header.mode.as_str()
            );
        }
        let f = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
        let mut photon = implode_core::photon::PhotonFile::open(f)?;
        let orig = photon.header().original_size;
        let offset = a.offset.unwrap_or(0);
        if offset > orig {
            anyhow::bail!("offset {offset} exceeds original size {orig}");
        }
        let len = a.length.unwrap_or((orig - offset) as usize);
        let t = std::time::Instant::now();
        let bytes = photon.range(offset, len)?;
        if stdout_requested {
            std::io::stdout().write_all(&bytes)?;
            eprintln!(
                "{} -> stdout  ({} bytes at offset {})",
                a.input,
                bytes.len(),
                offset
            );
        } else {
            if let Some(parent) = out_path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
                }
            }
            std::fs::write(&out_path, &bytes).map_err(|e| io(out_path.display(), e))?;
            println!(
                "{} -> {}  ({} bytes at offset {}, {:.1} MB/s)",
                a.input,
                out_path.display(),
                bytes.len(),
                offset,
                (bytes.len() as f64 / (1 << 20) as f64) / t.elapsed().as_secs_f64().max(1e-9)
            );
        }
        return Ok(());
    }

    // The decoder needs no seeking: the chunk table is in the header and payloads follow in
    // table order, so a pipe works as well as a file.
    let (mut reader, file_len): (Box<dyn Read>, Option<u64>) = if a.input == "-" {
        (Box::new(std::io::stdin()), None)
    } else {
        let f = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
        let n = f.metadata().map_err(|e| io(&a.input, e))?.len();
        (Box::new(f), Some(n))
    };
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent.display(), e))?;
        }
    }
    let tmp = tmp_path(&out_path);
    let sink_file = std::fs::File::create(&tmp).map_err(|e| io(tmp.display(), e))?;
    let mut sink = BufWriter::with_capacity(1 << 20, sink_file);

    let mut ctl = Control::new().with_threads(a.threads);
    ctl.max_output_bytes = a.max_output;
    ctl.max_expansion_ratio = a.max_ratio;
    ctl.extra_dicts = extra_dicts;
    if a.progress || a.verbose {
        ctl = ctl.with_progress(progress_printer());
    }
    let cancel = Arc::new(AtomicBool::new(false));
    install_cancel_handler(cancel.clone());
    ctl = ctl.with_cancel(cancel);

    let t = std::time::Instant::now();
    let rep = match implode_core::stream::decompress_stream(&mut reader, &mut sink, &mut ctl) {
        Ok(rep) => rep,
        Err(e) => {
            drop(sink);
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    };
    let us = t.elapsed().as_micros() as u64;
    if let Err(e) = sink.flush() {
        drop(sink);
        let _ = std::fs::remove_file(&tmp);
        return Err(io(tmp.display(), e));
    }
    drop(sink);
    // The streaming decoder stops at the last chunk the table declares; a file with bytes
    // after that is not the container its header says it is. The buffer API rejects it, so
    // the CLI (which knows the input length) does too.
    if let Some(n) = file_len {
        if rep.file_size != n {
            let _ = std::fs::remove_file(&tmp);
            anyhow::bail!(
                "{}: container declares {} bytes but the file is {} bytes (trailing data)",
                a.input,
                rep.file_size,
                n
            );
        }
    }
    if let Err(e) = std::fs::rename(&tmp, &out_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(out_path.display(), e));
    }

    // Re-read the header for the report: it is tiny, and the stream API does not hand it
    // back because a streaming decoder should not have to keep it alive.
    let header = if a.input == "-" {
        None
    } else {
        let mut head = Vec::new();
        let mut f = std::fs::File::open(&a.input).map_err(|e| io(&a.input, e))?;
        read_prefix(&mut f, &mut head, 1 << 16)?;
        implode_core::Header::from_bytes(&head).ok().map(|(h, _)| h)
    };
    if let Some(header) = &header {
        apply_header_object_metadata(&out_path, header);
    }
    if trace_enabled() {
        eprintln!(
            "IMPLODE_TRACE dec_us={us} out={} chunks={} threads={}",
            rep.original_size, rep.chunks, a.threads
        );
    }
    println!(
        "{} -> {}  ({} bytes, {:.1} MB/s decode)",
        a.input,
        out_path.display(),
        rep.original_size,
        (rep.original_size as f64 / (1 << 20) as f64) / (us as f64 / 1e6)
    );
    if a.verbose {
        if let Some(header) = &header {
            println!("  content   : {}", header.content_type.as_str());
            println!("  mode      : {}", header.mode.as_str());
            println!("  chunks    : {}", header.chunks.len());
            println!("  header    : {} bytes", rep.header_len);
            println!("  flags     : {:#010b}", header.flags);
            if let Some(p) = header.tlv(implode_core::format::tlv::PIPELINE) {
                println!("  pipeline  : {}", String::from_utf8_lossy(p));
            }
            if header.dict_id != 0 {
                println!("  dict      : {}", header.dict_id);
            }
        }
        print_stats(&rep.stats);
        println!(
            "  checksum  : {}",
            if rep.checksum_verified {
                "verified"
            } else {
                "not checked"
            }
        );
        println!("  decode    : {}", fmt_us(us));
    }
    Ok(())
}

fn source_metadata(path: &Path) -> (Option<i64>, Option<u32>) {
    let Ok(metadata) = std::fs::metadata(path) else {
        return (None, None);
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o7777)
    };
    #[cfg(windows)]
    let mode = Some(if metadata.permissions().readonly() {
        0o444
    } else {
        0o644
    });
    #[cfg(not(any(unix, windows)))]
    let mode = None;
    (modified, mode)
}

fn apply_header_metadata(path: &Path, bytes: &[u8]) {
    if let Ok((header, _)) = implode_core::format::Header::from_bytes(bytes) {
        apply_header_object_metadata(path, &header);
    }
}

fn apply_header_object_metadata(path: &Path, header: &implode_core::format::Header) {
    let modified = header
        .tlv(implode_core::format::tlv::SOURCE_MTIME)
        .and_then(|raw| raw.try_into().ok())
        .map(i64::from_le_bytes)
        .unwrap_or(0);
    let unix_mode = header
        .tlv(implode_core::format::tlv::SOURCE_MODE)
        .and_then(|raw| raw.try_into().ok())
        .map(u32::from_le_bytes)
        .unwrap_or(0);
    let metadata = bundle::EntryMetadata {
        modified,
        unix_mode,
        ..Default::default()
    };
    let _ = bundle::apply_entry_metadata(path, &metadata);
}

fn zip_datetime_unix(time: zip::DateTime) -> i64 {
    let y = i64::from(time.year());
    let m = i64::from(time.month());
    let d = i64::from(time.day());
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400
        + i64::from(time.hour()) * 3_600
        + i64::from(time.minute()) * 60
        + i64::from(time.second())
}

/// Convert Unix seconds to the DOS/zip timestamp range (1980..=2107).
fn unix_to_zip_datetime(seconds: i64) -> Option<zip::DateTime> {
    if seconds <= 0 {
        return None;
    }
    let days = seconds.div_euclid(86_400);
    let time = seconds.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    if month <= 2 {
        year += 1;
    }
    if !(1980..=2107).contains(&year) {
        return None;
    }
    let hour = time / 3_600;
    let minute = (time % 3_600) / 60;
    let second = time % 60;
    zip::DateTime::from_date_and_time(
        year as u16,
        month as u8,
        day as u8,
        hour as u8,
        minute as u8,
        second as u8,
    )
    .ok()
}

fn default_recompress_output(input: &Path) -> PathBuf {
    let parent = input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    let stem = input
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive".into());
    let output_name = if input
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
    {
        format!("{stem}.implode.vdx")
    } else {
        format!("{stem}.vdx")
    };
    match parent {
        Some(parent) => parent.join(output_name),
        None => PathBuf::from(output_name),
    }
}

struct ZipEntryMeta {
    index: usize,
    name: String,
    size: u64,
    is_dir: bool,
    metadata: Vec<u8>,
}

/// A streaming `IDXB3` reader over ZIP entries, including metadata, empty
/// directories, and the archive-level comment. Only one entry is materialised
/// at a time.
struct ZipBundleReader {
    archive: zip::ZipArchive<std::fs::File>,
    entries: Vec<ZipEntryMeta>,
    prefix: Vec<u8>,
    prefix_pos: usize,
    next: usize,
    current: Vec<u8>,
    current_pos: usize,
    total_len: u64,
}

impl ZipBundleReader {
    fn new(path: &Path) -> anyhow::Result<Self> {
        let file = std::fs::File::open(path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let archive_comment = archive.comment().to_vec();
        let mut entries = Vec::new();
        // magic + entry count + archive metadata length, plus the comment.
        let mut total_len = 17u64 + archive_comment.len() as u64;
        for index in 0..archive.len() {
            let entry = archive.by_index(index)?;
            let name = entry.name().context("invalid ZIP entry name")?.to_string();
            bundle::validate_relative_path(&name)?;
            let is_dir = entry.is_dir();
            let size = if is_dir { 0 } else { entry.size() };
            let modified = entry.last_modified().map(zip_datetime_unix).unwrap_or(0);
            let mode = entry.unix_mode().unwrap_or(0);
            let comment = entry.comment().as_bytes();
            let extra = entry.extra_data().unwrap_or_default();
            let metadata = bundle::encode_metadata(
                modified,
                mode,
                comment,
                &extra,
                entry.external_attributes(),
                entry.system() as u32,
            );
            total_len += 1 + 4 + name.len() as u64 + 8 + 4 + metadata.len() as u64 + size;
            entries.push(ZipEntryMeta {
                index,
                name,
                size,
                is_dir,
                metadata,
            });
        }
        if entries.is_empty() {
            anyhow::bail!("archive contains no files");
        }
        let mut prefix = Vec::with_capacity(17 + archive_comment.len());
        prefix.extend_from_slice(bundle::MAGIC_V3);
        prefix.extend_from_slice(&(entries.len() as u64).to_le_bytes());
        prefix.extend_from_slice(&(archive_comment.len() as u32).to_le_bytes());
        prefix.extend_from_slice(&archive_comment);
        Ok(Self {
            archive,
            entries,
            prefix,
            prefix_pos: 0,
            next: 0,
            current: Vec::new(),
            current_pos: 0,
            total_len,
        })
    }
}

impl Read for ZipBundleReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.prefix_pos < self.prefix.len() {
                let count = (self.prefix.len() - self.prefix_pos).min(out.len());
                out[..count]
                    .copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + count]);
                self.prefix_pos += count;
                return Ok(count);
            }
            if self.current_pos < self.current.len() {
                let count = (self.current.len() - self.current_pos).min(out.len());
                out[..count]
                    .copy_from_slice(&self.current[self.current_pos..self.current_pos + count]);
                self.current_pos += count;
                return Ok(count);
            }
            if self.next >= self.entries.len() {
                return Ok(0);
            }
            let entry = &self.entries[self.next];
            self.next += 1;
            self.current.clear();
            self.current_pos = 0;
            self.current.push(if entry.is_dir { 0 } else { 1 });
            self.current
                .extend_from_slice(&(entry.name.len() as u32).to_le_bytes());
            self.current.extend_from_slice(entry.name.as_bytes());
            self.current.extend_from_slice(&entry.size.to_le_bytes());
            self.current
                .extend_from_slice(&(entry.metadata.len() as u32).to_le_bytes());
            self.current.extend_from_slice(&entry.metadata);
            if !entry.is_dir {
                let mut file = self
                    .archive
                    .by_index(entry.index)
                    .map_err(std::io::Error::other)?;
                file.read_to_end(&mut self.current)
                    .map_err(std::io::Error::other)?;
            }
        }
    }
}

fn compress_archive_reader<R: Read>(
    reader: R,
    input_len: Option<u64>,
    output: &Path,
    dry_run: bool,
    name: &str,
    mode: Mode,
    level: u8,
    source: Option<&Path>,
) -> anyhow::Result<implode_core::parallel::CompressReport> {
    let mut options = CompressOptions::new(mode, level);
    options.threads = 0;
    options.name = name.to_string();
    if let Some(source) = source {
        options.source_name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let (mtime, file_mode) = source_metadata(source);
        options.source_mtime = mtime;
        options.source_mode = file_mode;
    }
    let mut ctl = Control::new().with_threads(0);
    ctl.input_len = input_len;
    ctl.verify = true;

    if dry_run {
        let mut sink = std::io::Cursor::new(Vec::<u8>::new());
        let report =
            implode_core::stream::compress_stream_seek(reader, &mut sink, &options, &mut ctl)?;
        return Ok(report);
    }

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let tmp = output.with_extension("vdx.tmp");
    let sink = std::fs::File::create(&tmp)?;
    let report = implode_core::stream::compress_stream_seek(reader, sink, &options, &mut ctl)?;
    std::fs::rename(&tmp, output)?;
    Ok(report)
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(name: &str) -> anyhow::Result<Self> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("implode-{name}-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Import an external archive format with the corresponding CLI tool.
///
/// RAR and 7z are container formats with their own codecs; keeping those
/// implementations out of the core avoids a large dependency and licensing
/// surface. The tools are only needed for this import path, and the resulting
/// extracted files still become a normal navigable `IDXB3` bundle.
fn external_archive_bundle(input: &Path) -> anyhow::Result<Vec<u8>> {
    let lower = input.to_string_lossy().to_ascii_lowercase();
    let mut head = [0u8; 8];
    let read = std::fs::File::open(input)?.read(&mut head)?;
    let head = &head[..read];
    let is_rar = lower.ends_with(".rar") || head.starts_with(b"Rar!\x1a\x07");
    let is_7z = lower.ends_with(".7z") || head.starts_with(b"7z\xbc\xaf\x27\x1c");
    if !is_rar && !is_7z {
        anyhow::bail!("not a RAR or 7z archive: {}", input.display());
    }
    let tool = if is_rar {
        tools::discover_rar().ok_or_else(|| {
            anyhow::anyhow!(
                "RAR import needs WinRAR's Rar.exe; install WinRAR, or use --preserve-container"
            )
        })?
    } else {
        tools::discover_7z().ok_or_else(|| {
            anyhow::anyhow!("7z import needs 7z.exe; install 7-Zip, or use --preserve-container")
        })?
    };
    let temp = TempDirGuard::new(if is_rar { "rar-import" } else { "7z-import" })?;
    let output = if is_rar {
        std::process::Command::new(&tool)
            .arg("x")
            .arg("-y")
            .arg("-o+")
            .arg(input)
            .arg(format!("{}\\", temp.0.display()))
            .output()?
    } else {
        std::process::Command::new(&tool)
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", temp.0.display()))
            .arg(input)
            .output()?
    };
    if !output.status.success() {
        anyhow::bail!(
            "{} failed to extract {}: {}",
            tool.display(),
            input.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let mut roots = Vec::new();
    for entry in std::fs::read_dir(&temp.0)? {
        roots.push(entry?.path());
    }
    if roots.is_empty() {
        anyhow::bail!("{} contains no files", input.display());
    }
    roots.sort();
    bundle::pack(&roots)
}

/// Decompress a supported archive into one Implode `.vdx` payload without
/// materialising the whole decompressed archive in RAM.
///
/// Stream archives become one compressed payload (for a tarball, the tar
/// bytes). ZIPs become an `IDXB3` bundle; only one ZIP entry is held at a time.
/// With `--preserve-container`, the original archive bytes become the payload
/// instead, which gives a byte-identical round trip.
fn convert_archive_to_vdx(
    a: &RecompressArgs,
    output: &Path,
    mode: Mode,
    requested_level: u8,
) -> anyhow::Result<()> {
    let level = match (mode, requested_level) {
        (Mode::Fast, 0) => 0,
        (Mode::Balanced, 0) => 2,
        (Mode::Neutron, 0) => 2,
        (Mode::Hadron, 0) => 2,
        (Mode::BytePlane4, 0) => 0,
        _ => requested_level,
    };
    if a.input
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
    {
        anyhow::bail!("input is already a .vdx archive; use `implode dc`, `open`, or `info`");
    }
    if !a.dry_run && output.exists() && !a.force {
        anyhow::bail!(
            "output already exists (use --force to overwrite): {}",
            output.display()
        );
    }
    let mut head = [0u8; 8];
    let read = std::fs::File::open(&a.input)?.read(&mut head)?;
    let head = &head[..read];
    let is_zip = head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08");
    let lower = a.input.to_string_lossy().to_ascii_lowercase();
    if !is_zip && (lower.ends_with(".zip") || lower.ends_with(".zipx")) {
        anyhow::bail!(
            "{} has a ZIP extension but is not a valid ZIP archive",
            a.input.display()
        );
    }

    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "archive.vdx".into());
    let mut report = if a.preserve_container {
        // Keep the container bytes exactly as they were. The source extension is
        // recorded so `implode dc` puts the original archive name back.
        let file = std::fs::File::open(&a.input)?;
        let input_len = file.metadata()?.len();
        let source_name = a
            .input
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.clone());
        compress_archive_reader(
            file,
            Some(input_len),
            output,
            a.dry_run,
            &source_name,
            mode,
            level,
            Some(&a.input),
        )?
    } else if is_zip {
        let reader = ZipBundleReader::new(&a.input)?;
        let input_len = reader.total_len;
        compress_archive_reader(
            reader,
            Some(input_len),
            output,
            a.dry_run,
            &name,
            mode,
            level,
            None,
        )?
    } else if lower.ends_with(".rar")
        || lower.ends_with(".7z")
        || head.starts_with(b"Rar!\x1a\x07")
        || head.starts_with(b"7z\xbc\xaf\x27\x1c")
    {
        let payload = external_archive_bundle(&a.input)?;
        let input_len = payload.len() as u64;
        compress_archive_reader(
            std::io::Cursor::new(payload),
            Some(input_len),
            output,
            a.dry_run,
            &name,
            mode,
            level,
            None,
        )?
    } else {
        let reader = sec::archive::open_decoded_stream(&a.input)?;
        compress_archive_reader(reader, None, output, a.dry_run, &name, mode, level, None)?
    };
    if a.preserve_container && !a.dry_run {
        preserve_compact_source_extension(output, &a.input)?;
        if let Ok(metadata) = std::fs::metadata(output) {
            report.file_size = metadata.len() as usize;
        }
    }

    if a.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "mode": if a.dry_run { "implode-vdx-dry-run" } else { "implode-vdx" },
                "input": a.input.display().to_string(),
                "output": output.display().to_string(),
                "input_bytes": report.original_size,
                "output_bytes": report.file_size,
                "ratio": report.ratio(),
            }))?
        );
    } else if !a.quiet {
        println!(
            "{} -> {}  ({} B -> {} B, {:.2}s{})",
            a.input.display(),
            output.display(),
            report.original_size,
            report.file_size,
            report.compress_us as f64 / 1_000_000.0,
            if a.dry_run { ", dry run" } else { "" }
        );
    }
    Ok(())
}

fn cmd_recompress(a: RecompressArgs) -> anyhow::Result<()> {
    let output = a
        .output
        .clone()
        .unwrap_or_else(|| default_recompress_output(&a.input));
    if output.as_os_str() == "-" {
        anyhow::bail!("recompress needs a file output; stdout is not supported");
    }
    if output
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("vdx"))
    {
        return convert_archive_to_vdx(&a, &output, Mode::Neutron, 2);
    }
    let progress = if a.quiet || a.json {
        false
    } else if a.progress {
        true
    } else if a.no_progress {
        false
    } else {
        std::io::stderr().is_terminal()
    };
    let opts = sec::archive::RecompressOptions {
        codec: a.codec,
        level: a.level,
        pool_mb: a.pool_mb,
        chunk_kb: a.chunk_kb,
        dry_run: a.dry_run,
        verify: a.verify,
        force: a.force,
        progress,
    };
    let stats = sec::archive::recompress(&a.input, &output, &opts)?;
    if a.json {
        let mut value = stats.to_json();
        if let Some(object) = value.as_object_mut() {
            object.insert("ok".into(), serde_json::json!(true));
        }
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else if !a.quiet {
        println!("{}", stats.summary());
    }
    Ok(())
}

fn cmd_export_zip(a: ExportZipArgs) -> anyhow::Result<()> {
    use zip::write::{SimpleFileOptions, ZipWriter};

    let payload = decompress_file_to_vec(
        &a.input,
        0,
        0,
        implode_core::parallel::DEFAULT_MAX_EXPANSION_RATIO,
        dictionary_extra(&a.dict)?,
    )?;
    let is_bundle = bundle::is_bundle(&payload);
    let is_zip = payload.starts_with(b"PK\x03\x04")
        || payload.starts_with(b"PK\x05\x06")
        || payload.starts_with(b"PK\x07\x08");
    if !is_bundle && !is_zip {
        anyhow::bail!(
            "{} is neither a bundle nor a preserved ZIP archive",
            a.input.display()
        );
    }
    let output = a.output.unwrap_or_else(|| a.input.with_extension("zip"));
    if output.as_os_str() == "-" {
        anyhow::bail!("export-zip needs a file output; stdout is not supported");
    }
    if output.exists() && !a.force {
        anyhow::bail!(
            "output already exists (use --force to overwrite): {}",
            output.display()
        );
    }
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    if is_zip && !is_bundle {
        std::fs::write(&output, &payload)?;
        println!(
            "{} -> {}  (preserved ZIP, {} bytes)",
            a.input.display(),
            output.display(),
            payload.len()
        );
        return Ok(());
    }
    let contents = bundle::parse(&payload)?;
    let tmp = output.with_extension("zip.tmp");
    let result = (|| -> anyhow::Result<()> {
        let mut writer = ZipWriter::new(std::fs::File::create(&tmp)?);
        if !contents.archive_comment.is_empty() {
            writer.set_raw_comment(contents.archive_comment.clone().into_boxed_slice())?;
        }
        for entry in &contents.entries {
            let mode = entry.metadata.unix_mode & 0o7777;
            let mut file_options =
                SimpleFileOptions::default().compression_method(if entry.is_dir {
                    zip::CompressionMethod::Stored
                } else {
                    zip::CompressionMethod::Deflated
                });
            if entry.metadata.external_attributes != 0 {
                file_options = file_options
                    .external_attributes(entry.metadata.external_attributes)
                    .system(zip::System::from(entry.metadata.system as u8));
            } else if mode != 0 {
                file_options = file_options.unix_permissions(mode);
            }
            if let Some(timestamp) = unix_to_zip_datetime(entry.metadata.modified) {
                file_options = file_options.last_modified_time(timestamp);
            }
            let mut file_options = file_options.into_full_options();
            if !entry.metadata.comment.is_empty() {
                if let Ok(comment) = String::from_utf8(entry.metadata.comment.clone()) {
                    file_options = file_options.with_file_comment(comment);
                }
            }
            let mut pos = 0usize;
            while pos + 4 <= entry.metadata.extra.len() {
                let header_id =
                    u16::from_le_bytes(entry.metadata.extra[pos..pos + 2].try_into().unwrap());
                let len =
                    u16::from_le_bytes(entry.metadata.extra[pos + 2..pos + 4].try_into().unwrap())
                        as usize;
                pos += 4;
                if pos + len > entry.metadata.extra.len() {
                    break;
                }
                let _ = file_options.add_extra_field(
                    header_id,
                    &entry.metadata.extra[pos..pos + len],
                    false,
                );
                pos += len;
            }
            if entry.is_dir {
                writer.add_directory(&entry.path, file_options)?;
            } else {
                let end = entry
                    .data_offset
                    .checked_add(entry.size as usize)
                    .context("bundle entry too large")?;
                let data = payload
                    .get(entry.data_offset..end)
                    .context("truncated bundle entry")?;
                writer.start_file(&entry.path, file_options)?;
                writer.write_all(data)?;
            }
        }
        let file = writer.finish()?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    std::fs::rename(&tmp, &output).map_err(|e| io(output.display(), e))?;
    println!(
        "{} -> {}  ({} items)",
        a.input.display(),
        output.display(),
        bundle::list(&payload)?.len()
    );
    Ok(())
}

fn cmd_list(a: ListArgs) -> anyhow::Result<()> {
    let payload = decompress_file_to_vec(
        Path::new(&a.input),
        0,
        0,
        implode_core::parallel::DEFAULT_MAX_EXPANSION_RATIO,
        dictionary_extra(&a.dict)?,
    )?;
    if bundle::is_bundle(&payload) {
        for entry in bundle::list(&payload)? {
            let kind = if entry.is_dir { "dir " } else { "file" };
            println!("{kind} {:>12}  {}", entry.size, entry.path);
        }
    } else {
        let name = header_from_file(Path::new(&a.input))
            .as_ref()
            .and_then(source_name_from_header)
            .or_else(|| {
                a.input
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "output".into());
        println!("file  {:>12}  {name}", payload.len());
    }
    Ok(())
}

fn cmd_extract(a: ExtractArgs) -> anyhow::Result<()> {
    if a.output.as_deref() == Some(Path::new("-")) {
        return extract_to_stdout(a);
    }
    let input_name = a.input.to_string_lossy().into_owned();
    let header = header_from_file(Path::new(&a.input));
    let mut out_path = a
        .output
        .clone()
        .unwrap_or_else(|| default_out_name(&input_name));
    if a.output.is_none() {
        if let Some(name) = header.as_ref().and_then(source_name_from_header) {
            out_path.set_file_name(name);
        } else if let Some(extension) = header.as_ref().and_then(source_extension_from_header) {
            out_path.set_extension(extension);
        }
    }
    let destination = a
        .output
        .clone()
        .unwrap_or_else(|| default_extract_destination(Path::new(&a.input)));
    let tmp = tmp_path(&out_path);
    let mut sink = ExtractSink::new(tmp.clone(), destination.clone(), &a.entries, a.force);
    let file = std::fs::File::open(&a.input).map_err(|e| io(a.input.display(), e))?;
    let file_len = file.metadata().map_err(|e| io(a.input.display(), e))?.len();
    let mut ctl = Control::new();
    ctl.max_expansion_ratio = implode_core::parallel::DEFAULT_MAX_EXPANSION_RATIO;
    ctl.extra_dicts = dictionary_extra(&a.dict)?;
    let decoded = implode_core::stream::decompress_stream(
        &mut std::io::BufReader::with_capacity(1 << 20, file),
        &mut sink,
        &mut ctl,
    )
    .map_err(|e| sink.explain(e))
    .and_then(|rep| {
        if rep.file_size != file_len {
            anyhow::bail!(
                "{}: container declares {} bytes but the file is {} bytes (trailing data)",
                a.input.display(),
                rep.file_size,
                file_len
            );
        }
        Ok(rep)
    })
    .and_then(|rep| Ok((rep, sink.finish()?)));
    let (rep, extracted) = match decoded {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    match extracted {
        Extracted::Bundle(written) => {
            println!(
                "{} -> {}  ({} items)",
                a.input.display(),
                destination.display(),
                written.len()
            );
        }
        Extracted::File => {
            let place = || -> anyhow::Result<()> {
                if !a.entries.is_empty() {
                    anyhow::bail!(
                        "{} is a single-file archive, not a bundle",
                        a.input.display()
                    );
                }
                if out_path.exists() && !a.force {
                    anyhow::bail!(
                        "output already exists (use --force to overwrite): {}",
                        out_path.display()
                    );
                }
                if let Some(parent) = out_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        std::fs::create_dir_all(parent)?;
                    }
                }
                if out_path.exists() {
                    std::fs::remove_file(&out_path).map_err(|e| io(out_path.display(), e))?;
                }
                std::fs::rename(&tmp, &out_path).map_err(|e| io(out_path.display(), e))?;
                Ok(())
            };
            if let Err(e) = place() {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            if let Some(header) = &header {
                apply_header_object_metadata(&out_path, header);
            }
            println!(
                "{} -> {}  ({} bytes)",
                a.input.display(),
                out_path.display(),
                rep.original_size
            );
        }
    }
    Ok(())
}

/// `extract -o -`: one selected bundle entry, or a whole single-file archive, to stdout.
fn extract_to_stdout(a: ExtractArgs) -> anyhow::Result<()> {
    let payload = decompress_file_to_vec(
        Path::new(&a.input),
        0,
        0,
        implode_core::parallel::DEFAULT_MAX_EXPANSION_RATIO,
        dictionary_extra(&a.dict)?,
    )?;
    if bundle::is_bundle(&payload) {
        let contents = bundle::parse(&payload)?;
        if a.entries.len() != 1 {
            anyhow::bail!("stdout extraction needs exactly one selected file");
        }
        let name = a.entries[0].trim_matches('/');
        let entry = contents
            .entries
            .iter()
            .find(|entry| entry.path == name)
            .with_context(|| format!("bundle entry not found: {name}"))?;
        if entry.is_dir {
            anyhow::bail!("{name} is a directory, not a file");
        }
        let end = entry
            .data_offset
            .checked_add(entry.size as usize)
            .context("bundle entry too large")?;
        std::io::stdout().write_all(&payload[entry.data_offset..end])?;
        return Ok(());
    }
    if !a.entries.is_empty() {
        anyhow::bail!(
            "{} is a single-file archive, not a bundle",
            a.input.display()
        );
    }
    std::io::stdout().write_all(&payload)?;
    Ok(())
}

fn cmd_info(a: InfoArgs) -> anyhow::Result<()> {
    let mut file = std::fs::File::open(&a.input).map_err(|e| io(a.input.display(), e))?;
    let file_len = file.metadata().map_err(|e| io(a.input.display(), e))?.len();
    let mut head = Vec::new();
    read_prefix(&mut file, &mut head, 1 << 17)?;
    if head.starts_with(&implode_core::dict::DICT_MAGIC) {
        drop(file);
        let bytes = std::fs::read(&a.input).map_err(|e| io(a.input.display(), e))?;
        let dictionary = Dictionary::from_file_bytes(&bytes)?;
        println!("file          {}", a.input.display());
        println!("format        VDXD dictionary");
        println!("dictionary id {}", dictionary.id);
        println!("payload       {} bytes", dictionary.payload.len());
        println!("fingerprint   {:016x}", dictionary.fingerprint);
        println!("corpus        {} bytes", dictionary.corpus_bytes);
        return Ok(());
    }
    let (header, header_len) = implode_core::format::Header::from_bytes(&head)?;
    let body_len = file_len.saturating_sub(header_len as u64);
    if header.compressed_size != body_len {
        anyhow::bail!(
            "corrupt header: declares a {}-byte body but the container has {body_len}",
            header.compressed_size
        );
    }
    if header.tlv(implode_core::format::tlv::BYTE_PLANE4).is_none() {
        let declared: u64 = header
            .chunks
            .iter()
            .map(|chunk| u64::from(chunk.original_size))
            .sum();
        if declared != header.original_size {
            anyhow::bail!(
                "corrupt header: chunk table covers {declared} bytes but the header declares {}",
                header.original_size
            );
        }
        for chunk in &header.chunks {
            if chunk.original_size > implode_core::parallel::MAX_CHUNK_ORIGINAL {
                anyhow::bail!(
                    "corrupt header: chunk declares {} original bytes, over the {} byte limit",
                    chunk.original_size,
                    implode_core::parallel::MAX_CHUNK_ORIGINAL
                );
            }
        }
    }
    let ratio = if header.original_size == 0 {
        100.0
    } else {
        header.compressed_size as f64 / header.original_size as f64 * 100.0
    };
    println!("file          {}", a.input.display());
    println!("format        .vdx / version {}", header.version);
    println!("mode          {}", header.mode.as_str());
    println!("content       {:?}", header.content_type);
    println!("original      {} bytes", header.original_size);
    println!(
        "compressed    {} bytes ({ratio:.2}% of original)",
        header.compressed_size
    );
    println!(
        "container     {} bytes (header {header_len}, body {})",
        file_len,
        file_len - header_len as u64
    );
    println!("chunks        {}", header.chunks.len());
    println!("checksum      {:016x}", header.checksum);
    if let Some(payload) = header.tlv(implode_core::format::tlv::DICT_PAYLOAD) {
        println!(
            "dictionary    {} (embedded, {} bytes)",
            header.dict_id,
            payload.len()
        );
    } else {
        println!("dictionary    {}", header.dict_id);
    }
    if let Some(lossy) = header.lossy {
        println!("lossy         quality {}", lossy.quality);
    } else {
        println!("lossless      yes");
    }
    Ok(())
}

fn cmd_verify(a: VerifyArgs) -> anyhow::Result<()> {
    let file = std::fs::File::open(&a.input).map_err(|e| io(a.input.display(), e))?;
    let file_len = file.metadata().map_err(|e| io(a.input.display(), e))?.len();
    let mut ctl = Control::new().with_threads(a.threads);
    ctl.extra_dicts = dictionary_extra(&a.dict)?;
    let started = std::time::Instant::now();
    let rep = implode_core::stream::decompress_stream(
        &mut std::io::BufReader::with_capacity(1 << 20, file),
        &mut std::io::sink(),
        &mut ctl,
    )?;
    if rep.file_size != file_len {
        anyhow::bail!(
            "{}: container declares {} bytes but the file is {} bytes (trailing data)",
            a.input.display(),
            rep.file_size,
            file_len
        );
    }
    let elapsed = started.elapsed().as_secs_f64().max(1e-9);
    println!(
        "{}: OK - {} bytes restored in {:.2}s ({:.1} MB/s)",
        a.input.display(),
        rep.original_size,
        elapsed,
        (rep.original_size as f64 / (1 << 20) as f64) / elapsed
    );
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
        anyhow::bail!(
            "no corpora found under {}. Build them first (see README).",
            a.corpus.display()
        );
    }
    println!(
        "corpora: {}",
        corpora
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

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
        println!(
            "\n=== {} ({} bytes) ===",
            case.corpus,
            case.rows.first().map(|r| r.original).unwrap_or(0)
        );
        println!(
            "{:<20} {:>12} {:>8} {:>12}",
            "tool", "bytes", "ratio", "compress"
        );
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
    if a.id == NO_DICT || (1..=4).contains(&a.id) {
        anyhow::bail!(
            "custom dictionary ids must be 5 or higher; ids 0-4 are reserved for built-ins/no dictionary"
        );
    }
    let mut corpus: Vec<Vec<u8>> = Vec::with_capacity(a.corpus.len());
    for p in &a.corpus {
        corpus.push(std::fs::read(p).map_err(|e| io(p.display(), e))?);
    }
    let cfg = TrainConfig {
        target_size: a.size,
        min_ngram: a.min_ngram.max(2),
        max_ngram: a.max_ngram.max(a.min_ngram.max(2)),
        min_docs: a.min_docs,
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
    let bytes = if a.raw {
        d.payload.clone()
    } else {
        d.to_file_bytes()
    };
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

fn read_prefix(r: &mut dyn Read, out: &mut Vec<u8>, n: usize) -> anyhow::Result<()> {
    let mut buf = [0u8; 8 << 10];
    while out.len() < n {
        let step = (n - out.len()).min(buf.len());
        match r.read(&mut buf[..step]) {
            Ok(0) => break,
            Ok(k) => out.extend_from_slice(&buf[..k]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(anyhow::Error::new(e)),
        }
    }
    Ok(())
}

/// `<path>.tmp`, next to `path` so the final rename stays on one volume.
fn tmp_path(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".tmp");
    PathBuf::from(s)
}

/// A one-line progress display on stderr, redrawn in place at most ten times a second.
fn progress_printer() -> impl FnMut(Progress) + Send + 'static {
    let mut last = std::time::Instant::now()
        .checked_sub(std::time::Duration::from_secs(1))
        .unwrap_or_else(std::time::Instant::now);
    move |p: Progress| {
        let done = p.chunks_total > 0 && p.chunks_done == p.chunks_total;
        if !done && last.elapsed() < std::time::Duration::from_millis(100) {
            return;
        }
        last = std::time::Instant::now();
        let pct = if p.chunks_total > 0 {
            100.0 * p.chunks_done as f64 / p.chunks_total as f64
        } else {
            0.0
        };
        let total = if p.chunks_total > 0 {
            p.chunks_total.to_string()
        } else {
            "?".to_string()
        };
        eprint!(
            "\r  {:>5.1}%  in {:>8.1} MiB  out {:>8.1} MiB  chunk {}/{}      ",
            pct,
            p.bytes_in as f64 / (1u64 << 20) as f64,
            p.bytes_out as f64 / (1u64 << 20) as f64,
            p.chunks_done,
            total,
        );
        if done {
            eprintln!();
        }
    }
}

/// Ask the OS to set the cancel token on Ctrl+C instead of killing the process.
///
/// The first press cancels the run (the CLI then deletes its `.tmp` file and exits with an
/// error); a second press is passed to the default handler so a stuck process can always be
/// killed the usual way.
#[cfg(windows)]
fn install_cancel_handler(flag: Arc<AtomicBool>) {
    use std::sync::atomic::AtomicU32;
    use std::sync::OnceLock;
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    static PRESSES: AtomicU32 = AtomicU32::new(0);
    extern "system" fn on_ctrl(_kind: u32) -> i32 {
        if PRESSES.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(f) = FLAG.get() {
                f.store(true, Ordering::SeqCst);
            }
            return 1;
        }
        0
    }
    let _ = FLAG.set(flag);
    // Safety: the handler only touches process-wide atomics and the flag it was given.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), 1);
    }
}

#[cfg(not(windows))]
fn install_cancel_handler(flag: Arc<AtomicBool>) {
    use std::sync::OnceLock;
    static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();
    static PRESSES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    extern "C" fn on_signal(_sig: i32) {
        if PRESSES.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(f) = FLAG.get() {
                f.store(true, Ordering::SeqCst);
            }
            return;
        }
        // Second press: restore the default disposition and re-raise.
        unsafe {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::raise(libc::SIGINT);
        }
    }
    let _ = FLAG.set(flag);
    unsafe {
        libc::signal(libc::SIGINT, on_signal as libc::sighandler_t);
    }
}

fn default_out_name(input: &str) -> PathBuf {
    let p = Path::new(input);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "out".into());
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(stem),
        _ => PathBuf::from(stem),
    }
}

/// The compact `vx` header omits informational TLVs, including
/// `SOURCE_FORMAT`. For tiny files that would make `dc` drop the original
/// extension. Expand just those archives to the full header before publishing.
fn preserve_compact_source_extension(path: &Path, input: &Path) -> anyhow::Result<()> {
    let Some(extension) = input.extension() else {
        return Ok(());
    };
    let extension = extension.to_string_lossy().to_ascii_lowercase();
    if extension.is_empty() {
        return Ok(());
    }
    let mut file = std::fs::File::open(path)?;
    let mut magic = [0u8; 2];
    if std::io::Read::read_exact(&mut file, &mut magic).is_err() || &magic != b"vx" {
        return Ok(());
    }
    drop(file);
    let bytes = std::fs::read(path)?;
    let (mut header, header_len) = implode_core::format::Header::from_bytes(&bytes)?;
    if header
        .tlv(implode_core::format::tlv::SOURCE_FORMAT)
        .is_some()
    {
        return Ok(());
    }
    header.extra.push((
        implode_core::format::tlv::SOURCE_FORMAT,
        extension.into_bytes(),
    ));
    let mut expanded = header.to_bytes();
    expanded.extend_from_slice(&bytes[header_len..]);
    std::fs::write(path, expanded)?;
    Ok(())
}

/// Default extraction directory for a `.vdx` bundle: the directory that
/// contains the archive. Bundle entries already carry their root folder name,
/// so adding the archive stem would create `archive/archive/...`.
fn default_extract_destination(input: &Path) -> PathBuf {
    match input
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        Some(parent) => parent.to_path_buf(),
        None => PathBuf::from("."),
    }
}

/// Read enough of a container to parse its header without loading the body.
fn header_from_file(path: &Path) -> Option<implode_core::format::Header> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut head = Vec::new();
    read_prefix(&mut file, &mut head, 1 << 17).ok()?;
    implode_core::format::Header::from_bytes(&head)
        .ok()
        .map(|(header, _)| header)
}

/// Decode a regular file through the streaming API. The compressed container is never
/// held in memory; only the decoded payload (which bundle parsing needs) is.
pub(crate) fn decompress_file_to_vec(
    path: &Path,
    threads: usize,
    max_output: u64,
    max_ratio: u32,
    extra_dicts: Vec<(u32, Vec<u8>)>,
) -> anyhow::Result<Vec<u8>> {
    let file = std::fs::File::open(path).map_err(|e| io(path.display(), e))?;
    let file_len = file.metadata().map_err(|e| io(path.display(), e))?.len();
    let mut ctl = Control::new().with_threads(threads);
    ctl.max_output_bytes = max_output;
    ctl.max_expansion_ratio = max_ratio;
    ctl.extra_dicts = extra_dicts;
    let mut payload = Vec::new();
    let rep = implode_core::stream::decompress_stream(
        &mut std::io::BufReader::with_capacity(1 << 20, file),
        &mut payload,
        &mut ctl,
    )?;
    if rep.file_size != file_len {
        anyhow::bail!(
            "{}: container declares {} bytes but the file is {} bytes (trailing data)",
            path.display(),
            rep.file_size,
            file_len
        );
    }
    Ok(payload)
}

/// The original name recorded in the container's `SOURCE_NAME` TLV.
fn source_name_from_header(header: &implode_core::format::Header) -> Option<String> {
    let raw = header.tlv(implode_core::format::tlv::SOURCE_NAME)?;
    let name = std::str::from_utf8(raw).ok()?.trim();
    let path = Path::new(name);
    if name.is_empty()
        || path.is_absolute()
        || path.components().count() != 1
        || name == "."
        || name == ".."
    {
        return None;
    }
    Some(name.to_string())
}

/// The original extension recorded in the container's `SOURCE_FORMAT` TLV.
/// Compressing `notes.txt` now writes `notes.vdx`, so decompression uses this
/// to put the `.txt` back instead of producing an extension-less `notes`.
fn source_extension_from_header(header: &implode_core::format::Header) -> Option<String> {
    let raw = header.tlv(implode_core::format::tlv::SOURCE_FORMAT)?;
    let extension = std::str::from_utf8(raw).ok()?.trim();
    if extension.is_empty() || extension.len() > 16 {
        None
    } else {
        Some(extension.to_ascii_lowercase())
    }
}

fn dictionary_extra(spec: &str) -> anyhow::Result<Vec<(u32, Vec<u8>)>> {
    let dict = load_dict(spec)?;
    if dict.id == NO_DICT || dict.is_empty() {
        Ok(Vec::new())
    } else {
        Ok(vec![(dict.id, dict.payload)])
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
                anyhow::bail!(
                    "unknown dictionary {other:?}: want none|text|prose|code|rust|<path.dict>"
                );
            }
            let bytes = std::fs::read(&p).map_err(|e| io(p.display(), e))?;
            // Try VDXD format first, then fall back to raw payload. A legacy file
            // with id 0 is remapped: id 0 means "no dictionary" on the wire.
            let mut d = Dictionary::from_file_bytes(&bytes).or_else(|_: implode_core::Error| {
                Ok::<Dictionary, implode_core::Error>(Dictionary {
                    id: 100,
                    payload: bytes.clone(),
                    fingerprint: implode_core::checksum::xxh64(&bytes),
                    corpus_bytes: 0,
                })
            })?;
            if d.id == NO_DICT {
                d.id = 100;
            }
            if (1..=4).contains(&d.id) {
                anyhow::bail!(
                    "{} uses dictionary id {}; custom ids must be 5 or higher",
                    p.display(),
                    d.id
                );
            }
            if d.is_empty() {
                anyhow::bail!("{} has an empty payload", p.display());
            }
            Ok(d)
        }
    }
}

fn size_delta(saved: i64) -> String {
    if saved >= 0 {
        format!("{saved} bytes saved")
    } else {
        format!("{} bytes larger", saved.saturating_neg())
    }
}

fn print_report(rep: &implode_core::parallel::CompressReport, wall_us: u64, threads: usize) {
    println!("--- implode -v ---");
    println!("  input        : {} bytes", rep.original_size);
    println!(
        "  output       : {} bytes ({} header + {} body)",
        rep.file_size,
        rep.header_len,
        rep.file_size - rep.header_len
    );
    println!(
        "  ratio        : {:.4} ({})",
        rep.ratio(),
        size_delta(rep.saved())
    );
    println!(
        "  route        : {} [{}]",
        rep.route.content.as_str(),
        rep.route.reason
    );
    println!("  passthrough  : {}", rep.route.passthrough);
    println!(
        "  chunks       : {} on {} thread(s)",
        rep.chunks,
        if threads == 0 { rep.threads } else { threads }
    );
    println!(
        "  compress     : {} ({:.1} MB/s wall, {:.1} MB/s engine)",
        fmt_us(wall_us),
        (rep.original_size as f64 / (1 << 20) as f64) / (wall_us as f64 / 1e6),
        rep.mb_per_sec()
    );
    if rep.verify_us > 0 {
        println!(
            "  verify       : {} (full decompress + compare)",
            fmt_us(rep.verify_us)
        );
    }
    if rep.verified {
        println!("  verified     : per-chunk decode + compare");
    }
    if rep.stats.literals + rep.stats.matches > 0 {
        print_stats(&rep.stats);
    }
}

fn print_stats(s: &implode_core::pipeline::generic::Stats) {
    let total_seqs = s.literals + s.matches;
    if total_seqs == 0 {
        return;
    }
    println!(
        "  sequences    : {} ({} literals, {} matches)",
        total_seqs, s.literals, s.matches
    );
    println!(
        "  rep matches  : {} ({:.1}% of matches)",
        s.rep_matches,
        pct(s.rep_matches, s.matches)
    );
    println!("  ldm matches  : {} ({} bytes)", s.ldm_matches, s.ldm_bytes);
    println!(
        "  literal bytes: {} ({:.1}% of input)",
        s.literal_bytes,
        pct(
            s.literal_bytes,
            s.literal_bytes + s.matched_bytes + s.ldm_bytes
        )
    );
    println!(
        "  matched bytes: {} ({:.1}% of input)",
        s.matched_bytes,
        pct(
            s.matched_bytes,
            s.literal_bytes + s.matched_bytes + s.ldm_bytes
        )
    );
    let streams = s.stream_flag
        + s.stream_lit
        + s.stream_len
        + s.stream_off
        + s.stream_rep
        + s.stream_low
        + s.stream_bits;
    if streams > 0 {
        println!(
            "  streams      : flag={} lit={} len={} off={} rep={} low={} bits={} tables+hdr={}",
            s.stream_flag,
            s.stream_lit,
            s.stream_len,
            s.stream_off,
            s.stream_rep,
            s.stream_low,
            s.stream_bits,
            s.coded_bytes.saturating_sub(streams)
        );
        let low_total: u64 = s.off_low_hist.iter().sum();
        if low_total > 0 {
            let mut top: Vec<(u64, usize)> = s
                .off_low_hist
                .iter()
                .enumerate()
                .map(|(v, &c)| (c, v))
                .collect();
            top.sort();
            top.reverse();
            let top4: Vec<String> = top
                .iter()
                .take(4)
                .map(|(c, v)| format!("{v}:{c}"))
                .collect();
            println!(
                "  off-low-nib  : [{}] ({} explicit offsets)",
                top4.join(" "),
                low_total
            );
        }
        let rep_total: u64 = s.rep_slot_hist.iter().sum();
        if rep_total > 0 {
            println!(
                "  rep-slots    : {:?} ({} rep matches)",
                s.rep_slot_hist, rep_total
            );
        }
        if s.new_count > 0 {
            println!(
                "  new-match    : {:.1} bytes mean over {} explicit matches",
                s.new_len_sum as f64 / s.new_count as f64,
                s.new_count
            );
        }
    }
    if s.matches > 0 {
        println!(
            "  match length : {:.1} bytes mean, {} over 64B ({:.1}% of matches)",
            s.match_len_sum as f64 / s.matches as f64,
            s.match_len_over64,
            pct(s.match_len_over64, s.matches)
        );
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
