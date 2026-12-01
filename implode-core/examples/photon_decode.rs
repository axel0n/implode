//! Measure in-process Photon full decode.
//!
//! Usage: `cargo run --release --example photon_decode -- <file.vdx> [iters]`

use std::fs::File;
use std::time::Instant;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: photon_decode <file.vdx> [iters]");
    let iters: usize = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let file = File::open(&path).expect("open vdx");
    let mut photon = implode_core::photon::PhotonFile::open(file).expect("parse container");
    let chunks = photon.chunk_count();
    let t = Instant::now();
    let mut total = 0usize;
    for _ in 0..iters {
        total += photon.read_all_parallel().expect("decode").len();
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "{path} chunks={chunks} iters={iters} bytes={total} \
         avg_ms={:.3} MB/s={:.1}",
        secs * 1000.0 / iters as f64,
        (total as f64 / (1 << 20) as f64) / secs.max(1e-12)
    );
}
