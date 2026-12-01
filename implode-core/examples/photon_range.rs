//! Measure in-process Photon range decode latency.
//!
//! Usage: `cargo run --release --example photon_range -- <file.vdx> [offset] [length] [iters]`

use std::fs::File;
use std::time::Instant;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: photon_range <file.vdx> [off] [len] [iters]");
    let off: u64 = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let len: usize = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(64 << 10);
    let iters: usize = std::env::args()
        .nth(4)
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);

    let file = File::open(&path).expect("open vdx");
    let mut photon = implode_core::photon::PhotonFile::open(file).expect("parse container");
    let chunks = photon.chunk_count();
    let t = Instant::now();
    let mut total = 0usize;
    for _ in 0..iters {
        total += photon.range(off, len).expect("range").len();
    }
    let secs = t.elapsed().as_secs_f64();
    println!(
        "{path} chunks={chunks} off={off} len={len} iters={iters} bytes={total} \
         avg_ms={:.3} MB/s={:.1}",
        secs * 1000.0 / iters as f64,
        (total as f64 / (1 << 20) as f64) / secs.max(1e-12)
    );
}
