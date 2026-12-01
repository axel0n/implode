//! Decode-throughput harness for the generic pipeline.
//!
//! Compresses a corpus once, then decodes the *same chunk payload* many times and
//! reports the median throughput. Everything runs warm in one process, so the numbers
//! are not polluted by CLI start-up, file I/O, or container overhead — this is the
//! number to optimise `decode_chunk` against.
//!
//! Usage: `cargo run --release --example decode_bench -- [corpus/text/all.bin] [iters]`

use implode_core::dict::Dictionary;
use implode_core::pipeline::generic::{decode_chunk, GenericTextBinaryPipeline};
use implode_core::Mode;
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .unwrap_or_else(|| "corpus/text/all.bin".to_string());
    let iters: usize = args.next().and_then(|s| s.parse().ok()).unwrap_or(200);

    let data = std::fs::read(&path).expect("read corpus");
    let dict = Dictionary::load(0, &[]).expect("empty dictionary");
    let pipe = GenericTextBinaryPipeline::new(0);

    let chunk = pipe
        .compress_chunk(&data, &dict, Mode::Balanced, data.len())
        .expect("compress");
    let payload = chunk.payload;
    eprintln!(
        "{}: {} -> {} bytes ({:.4} ratio), {} bytes original",
        path,
        data.len(),
        payload.len(),
        payload.len() as f64 / data.len() as f64,
        data.len()
    );

    // Warm up + correctness check.
    let (back, _) = decode_chunk(&payload, &dict).expect("decode");
    assert_eq!(back.as_slice(), data.as_slice(), "round trip diverged");

    // Allocation cost of the output buffer (part of every decode call).
    let t = Instant::now();
    for _ in 0..iters {
        let v = vec![0u8; data.len()];
        std::hint::black_box(&v);
    }
    let alloc = t.elapsed().as_secs_f64() / iters as f64;
    println!(
        "alloc+zero {:.2} ms ({:.0} MB/s)",
        alloc * 1e3,
        data.len() as f64 / alloc / 1e6
    );

    let mut times = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        let (out, _) = decode_chunk(&payload, &dict).expect("decode");
        let dt = t.elapsed();
        std::hint::black_box(out.len());
        times.push(dt.as_secs_f64());
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = times[times.len() / 2];
    let best = times[0];
    let mb = data.len() as f64 / (1 << 20) as f64;
    println!(
        "decode median {:.2} ms ({:.0} MB/s), best {:.2} ms ({:.0} MB/s), {} iters",
        median * 1e3,
        mb / median,
        best * 1e3,
        mb / best,
        iters
    );
}
