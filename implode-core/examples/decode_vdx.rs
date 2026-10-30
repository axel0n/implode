//! In-process `.vdx` decode throughput over a list of containers.
//!
//! Usage: `cargo run --release --example decode_vdx -- file1.vdx [file2.vdx ...]`

use implode_core::parallel::{decompress, DecompressOptions};
use std::time::Instant;

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: decode_vdx <file.vdx>...");
        std::process::exit(2);
    }
    let opts = DecompressOptions::default();
    let mut total_ns = 0u128;
    let mut total_bytes = 0usize;
    let mut total_lits = 0u64;
    let mut total_matches = 0u64;
    for path in &files {
        let file = std::fs::read(path).expect("read vdx");
        let t = Instant::now();
        let (out, stats) = decompress(&file, &opts).expect("decode");
        let ns = t.elapsed().as_nanos();
        total_ns += ns;
        total_bytes += out.len();
        total_lits += stats.literals;
        total_matches += stats.matches;
        println!(
            "{} bytes={} lits={} matches={} ms={:.3} MBps={:.1}",
            path,
            out.len(),
            stats.literals,
            stats.matches,
            ns as f64 / 1e6,
            out.len() as f64 / 1e6 / (ns as f64 / 1e9)
        );
        std::hint::black_box(out);
    }
    println!("lits={total_lits} matches={total_matches}");
    println!(
        "total bytes={} ms={:.3} MBps={:.1}",
        total_bytes,
        total_ns as f64 / 1e6,
        total_bytes as f64 / 1e6 / (total_ns as f64 / 1e9)
    );
}
