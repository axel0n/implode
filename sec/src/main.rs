//! Command-line interface for Short Echo Compression.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgAction, Parser, Subcommand};
use serde_json::json;

use sec::archive::{inspect_archive, recompress, RecompressOptions};
use sec::codec::codec_table;
use sec::stats::human_bytes;

#[derive(Parser, Debug)]
#[command(
    name = "sec",
    version,
    about = "Short Echo Compression - recompress archives through a bounded RAM pool with no intermediate disk write",
    after_help = "examples:\n  sec recompress old.tar.gz -o new.tar.zst -l 19\n  sec recompress app.zip -o app-small.zip -c zstd -l 19 --verify\n  sec recompress data.zip -o ignored.zip -c deflate -l 9 --dry-run\n  sec inspect archive.zip\n  sec codecs"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Stream-recompress an archive without a temporary file
    #[command(alias = "rc", alias = "echo")]
    Recompress(RecompressArgs),
    /// Show archive metadata
    #[command(alias = "info")]
    Inspect(InspectArgs),
    /// List codec availability and defaults
    Codecs(CodecsArgs),
}

#[derive(Parser, Debug)]
struct RecompressArgs {
    /// Archive to read
    input: PathBuf,
    /// New archive to write
    #[arg(short = 'o', long)]
    output: PathBuf,
    /// Target codec: auto, keep, store, deflate, gzip, bzip2, xz, lzma, zstd, brotli
    #[arg(short = 'c', long, default_value = "auto")]
    codec: String,
    /// Codec-specific compression level
    #[arg(short = 'l', long)]
    level: Option<i32>,
    /// RAM budget for the buffer pool, in MiB
    #[arg(long, default_value_t = 64.0)]
    pool_mb: f64,
    /// Size of each RAM buffer, in KiB
    #[arg(long, default_value_t = 1024)]
    chunk_kb: usize,
    /// Compress to a counting sink and write nothing
    #[arg(long)]
    dry_run: bool,
    /// Read the output back and verify CRCs
    #[arg(long)]
    verify: bool,
    /// Overwrite an existing output
    #[arg(short = 'f', long)]
    force: bool,
    /// Emit machine-readable JSON
    #[arg(long)]
    json: bool,
    /// Only print errors
    #[arg(short = 'q', long)]
    quiet: bool,
    /// Force the progress line on
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "no_progress")]
    progress: bool,
    /// Disable the progress line
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "progress")]
    no_progress: bool,
}

#[derive(Parser, Debug)]
struct InspectArgs {
    input: PathBuf,
    /// Decompress streams once to report exact size and CRC
    #[arg(long)]
    deep: bool,
    #[arg(long)]
    json: bool,
}

#[derive(Parser, Debug)]
struct CodecsArgs {
    #[arg(long)]
    json: bool,
}

fn show_progress(args: &RecompressArgs) -> bool {
    if args.quiet || args.json {
        return false;
    }
    if args.progress {
        return true;
    }
    if args.no_progress {
        return false;
    }
    std::io::stderr().is_terminal()
}

fn cmd_recompress(args: RecompressArgs) -> ExitCode {
    let progress = show_progress(&args);
    let options = RecompressOptions {
        codec: args.codec,
        level: args.level,
        pool_mb: args.pool_mb,
        chunk_kb: args.chunk_kb,
        dry_run: args.dry_run,
        verify: args.verify,
        force: args.force,
        progress,
    };

    match recompress(&args.input, &args.output, &options) {
        Ok(stats) => {
            if args.json {
                let mut value = stats.to_json();
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
            } else if !args.quiet {
                println!("{}", stats.summary());
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": false,
                        "error": err.to_string(),
                    }))
                    .unwrap()
                );
            }
            eprintln!("sec: {err}");
            ExitCode::from(2)
        }
    }
}

fn cmd_inspect(args: InspectArgs) -> ExitCode {
    match inspect_archive(&args.input, args.deep) {
        Ok(mut value) => {
            if args.json {
                if let Some(obj) = value.as_object_mut() {
                    obj.insert("ok".into(), json!(true));
                }
                println!("{}", serde_json::to_string_pretty(&value).unwrap());
                return ExitCode::SUCCESS;
            }

            if value["kind"] == "zip" {
                let path = value["path"].as_str().unwrap_or_default();
                let entries = value["entries"].as_array().cloned().unwrap_or_default();
                let raw = value["uncompressed_bytes"].as_u64().unwrap_or(0);
                let comp = value["compressed_bytes"].as_u64().unwrap_or(0);
                let ratio = if raw == 0 {
                    0.0
                } else {
                    comp as f64 / raw as f64
                };
                println!("{path}");
                println!("  kind        zip ({} entries)", entries.len());
                println!("  on disk     {}", human_bytes(comp));
                println!(
                    "  payload     {}  ({:.1}% of payload)",
                    human_bytes(raw),
                    ratio * 100.0
                );
                if let Some(comment) = value["comment"].as_str() {
                    if !comment.is_empty() {
                        println!("  comment     {comment:?}");
                    }
                }
                println!();
                println!(
                    "  {:<8} {:>10} {:>10} {:>7}  name",
                    "method", "raw", "stored", "ratio"
                );
                for entry in entries {
                    if entry["is_dir"].as_bool().unwrap_or(false) {
                        continue;
                    }
                    let method = entry["method"].as_str().unwrap_or("?");
                    let size = entry["size"].as_u64().unwrap_or(0);
                    let stored = entry["compressed"].as_u64().unwrap_or(0);
                    let ratio = entry["ratio"].as_f64().unwrap_or(0.0);
                    let name = entry["name"].as_str().unwrap_or("");
                    println!(
                        "  {method:<8} {:>10} {:>10} {:>6.1}%  {name}",
                        human_bytes(size),
                        human_bytes(stored),
                        ratio * 100.0
                    );
                }
            } else {
                let path = value["path"].as_str().unwrap_or_default();
                let codec = value["codec"].as_str().unwrap_or("?");
                let compressed = value["compressed_bytes"].as_u64().unwrap_or(0);
                println!("{path}");
                println!("  kind        stream ({codec})");
                println!("  on disk     {}", human_bytes(compressed));
                if let Some(raw) = value["uncompressed_bytes"].as_u64() {
                    let ratio = if raw == 0 {
                        0.0
                    } else {
                        compressed as f64 / raw as f64
                    };
                    println!(
                        "  payload     {}  ({:.1}%)",
                        human_bytes(raw),
                        ratio * 100.0
                    );
                    println!("  crc32       {:08x}", value["crc32"].as_u64().unwrap_or(0));
                } else {
                    println!("  payload     unknown (use --deep to decompress once)");
                }
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "ok": false,
                        "error": err.to_string(),
                    }))
                    .unwrap()
                );
            }
            eprintln!("sec: {err}");
            ExitCode::from(2)
        }
    }
}

fn cmd_codecs(args: CodecsArgs) -> ExitCode {
    let rows = codec_table();
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "codecs": rows,
                "zip_methods": ["store", "deflate", "bzip2", "lzma", "zstd"],
            }))
            .unwrap()
        );
        return ExitCode::SUCCESS;
    }

    println!("{:<8} {:>8} {:<8} zip", "codec", "default", "range");
    for row in rows {
        let name = row["name"].as_str().unwrap_or("?");
        let default = row["default_level"]
            .as_i64()
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".into());
        let range = row["levels"]
            .as_array()
            .map(|levels| {
                format!(
                    "{}-{}",
                    levels[0].as_i64().unwrap_or(0),
                    levels[1].as_i64().unwrap_or(0)
                )
            })
            .unwrap_or_else(|| "-".into());
        let zip = if row["zip"].as_bool().unwrap_or(false) {
            "yes"
        } else {
            "no"
        };
        println!("{name:<8} {default:>8} {range:<8} {zip}");
    }
    ExitCode::SUCCESS
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Recompress(args) => cmd_recompress(args),
        Command::Inspect(args) => cmd_inspect(args),
        Command::Codecs(args) => cmd_codecs(args),
    }
}
