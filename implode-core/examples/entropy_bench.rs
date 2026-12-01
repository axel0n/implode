//! Micro-benchmark: rANS vs Huffman single-symbol decode cost.
//!
//! Encodes a synthetic symbol stream under both coders and times *only* the decode
//! inner loop, so the comparison is apples-to-apples. Tells us whether switching a
//! stream to Huffman can actually buy decode speed in this engine.

use implode_core::entropy::huffman::{HuffmanBitReader, HuffmanCodec, HuffmanDual};
use implode_core::entropy::rans::{Model, RansDecoder, RansEncoder};
use implode_core::entropy::rans64::{Rans64Decoder, Rans64Encoder};
use std::time::Instant;

fn main() {
    // A realistic 8-symbol flag-like distribution.
    let n_sym = 8usize;
    let mut hist = vec![0u32; n_sym];
    let weights = [60u32, 22, 8, 5, 3, 1, 1, 0];
    let total = 171_316usize;
    let syms: Vec<usize> = {
        let wsum: u32 = weights.iter().sum();
        let mut out = Vec::with_capacity(total);
        let mut acc = 0u32;
        for (i, &w) in weights.iter().enumerate() {
            let count = total as u32 * w / wsum;
            for _ in 0..count {
                out.push(i);
            }
            acc += count;
        }
        while out.len() < total {
            out.push((acc % n_sym as u32) as usize);
        }
        out
    };
    for &s in &syms {
        hist[s] += 1;
    }

    // --- rANS ---
    let model = Model::from_histogram(n_sym, &hist);
    let mut enc = RansEncoder::default();
    enc.put_run(&syms, |_| &model);
    let rans_payload = enc.finish().unwrap();

    // --- Huffman ---
    let mut freqs = [0u32; 256];
    for (i, &c) in hist.iter().enumerate() {
        freqs[i] = c;
    }
    let codec = HuffmanCodec::new(&freqs);
    let mut hbuf = Vec::new();
    {
        use implode_core::entropy::rans::BitWriter;
        let mut w = BitWriter::new();
        for &s in &syms {
            codec.encode_into(&mut w, s as u8).unwrap();
        }
        hbuf = w.finish();
    }

    let iters = 2000;
    let bytes = syms.len();

    // rANS decode loop.
    let t = Instant::now();
    let mut sink = 0u64;
    for _ in 0..iters {
        let mut d = RansDecoder::new(&rans_payload).unwrap();
        for _ in 0..bytes {
            sink += d.decode(&model).unwrap() as u64;
        }
    }
    let rans = t.elapsed().as_secs_f64() / iters as f64;
    std::hint::black_box(sink);

    // --- rANS64 ---
    let mut enc64 = Rans64Encoder::new();
    enc64.put_run(&syms, |_| &model);
    let rans64_payload = enc64.finish().unwrap();
    let t = Instant::now();
    let mut sink = 0u64;
    for _ in 0..iters {
        let mut d = Rans64Decoder::new(&rans64_payload).unwrap();
        for _ in 0..bytes {
            sink += d.get(&model).unwrap() as u64;
        }
    }
    let rans64 = t.elapsed().as_secs_f64() / iters as f64;
    std::hint::black_box(sink);

    // Huffman decode loop.
    let t = Instant::now();
    let mut sink = 0u64;
    for _ in 0..iters {
        let mut r = HuffmanBitReader::new(&hbuf);
        for _ in 0..bytes {
            sink += codec.decode_one(&mut r).unwrap() as u64;
        }
    }
    let huff = t.elapsed().as_secs_f64() / iters as f64;
    std::hint::black_box(sink);

    let rns = rans * 1e9 / bytes as f64;
    let hns = huff * 1e9 / bytes as f64;

    // Dual (2-symbol-per-lookup) Huffman decode loop.
    let dual = HuffmanDual::new(&codec);
    let t = Instant::now();
    let mut sink = 0u64;
    for _ in 0..iters {
        let mut r = HuffmanBitReader::new(&hbuf);
        let mut i = 0usize;
        while i < bytes {
            let (a, b) = dual.decode_pair(&mut r).unwrap();
            sink += a as u64;
            i += 1;
            if let Some(b) = b {
                sink += b as u64;
                i += 1;
            }
        }
    }
    let dualt = t.elapsed().as_secs_f64() / iters as f64;
    std::hint::black_box(sink);
    let dns = dualt * 1e9 / bytes as f64;
    println!("symbols {bytes}");
    println!(
        "rANS   : {:.3} ms  ({:.2} ns/symbol, {:.0} Msym/s)",
        rans * 1e3,
        rns,
        bytes as f64 / rans / 1e6
    );
    let r64ns = rans64 * 1e9 / bytes as f64;
    println!(
        "rANS64 : {:.3} ms  ({:.2} ns/symbol, {:.0} Msym/s)",
        rans64 * 1e3,
        r64ns,
        bytes as f64 / rans64 / 1e6
    );
    println!(
        "Huffman: {:.3} ms  ({:.2} ns/symbol, {:.0} Msym/s)",
        huff * 1e3,
        hns,
        bytes as f64 / huff / 1e6
    );
    println!(
        "Dual   : {:.3} ms  ({:.2} ns/symbol, {:.0} Msym/s)",
        dualt * 1e3,
        dns,
        bytes as f64 / dualt / 1e6
    );
    println!(
        "rANS payload {} B, Huffman payload {} B",
        rans_payload.len(),
        hbuf.len()
    );
}
