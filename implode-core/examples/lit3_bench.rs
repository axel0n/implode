//! Micro-benchmark for the 3-model adaptive literal coder (`MixedLitModel3`).
//!
//! Replays a literal stream dumped by the encoder (`IMPLODE_DUMP_LITS=<dir>`) through
//! the reference per-literal `encode` and through `encode_block`, checks the payloads
//! are byte-identical, and reports best-of-N time for each.
//!
//! ```text
//! cargo run --release -p implode-core --example lit3_bench -- <lits.bin> [rounds]
//! ```
use std::time::Instant;

use implode_core::entropy::rc::{Lit3, MixedLitModel3, RangeEncoder};

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("usage: lit3_bench <lits.bin> [rounds]");
    let rounds: usize = args.next().map(|r| r.parse().unwrap()).unwrap_or(5);
    let d = std::fs::read(&path).expect("read dump");
    let n_ctx = u32::from_le_bytes(d[0..4].try_into().unwrap()) as usize;
    let move_bits = u32::from_le_bytes(d[4..8].try_into().unwrap());
    let n = u64::from_le_bytes(d[8..16].try_into().unwrap()) as usize;
    let mut lits = Vec::with_capacity(n);
    for r in d[16..].as_chunks::<9>().0.iter().take(n) {
        let u = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
        let pred = i16::from_le_bytes([r[7], r[8]]);
        lits.push(Lit3 {
            ctx1: u(0),
            ctx2: u(2),
            ctx3: u(4),
            byte: r[6],
            matched: if pred >= 0 { Some(pred as u8) } else { None },
        });
    }
    println!("{n} literals, n_ctx={n_ctx}, move_bits={move_bits}");

    let reference = || {
        let mut rc = RangeEncoder::new();
        let mut m = MixedLitModel3::new_with_move(n_ctx, 512, 4096, move_bits);
        for l in &lits {
            m.encode(
                &mut rc,
                l.ctx1 as usize,
                l.ctx2 as usize,
                l.ctx3 as usize,
                l.byte,
                l.matched,
            );
        }
        rc.finish()
    };
    let block = || {
        let mut m = MixedLitModel3::new_with_move(n_ctx, 512, 4096, move_bits);
        m.encode_block(lits.iter().copied())
    };

    let want = reference();
    let got = block();
    assert_eq!(want.len(), got.len(), "payload length differs");
    assert!(want == got, "payload bytes differ");
    println!("byte-identical: {} bytes", want.len());

    for (name, f) in [
        ("reference", &reference as &dyn Fn() -> Vec<u8>),
        ("block", &block),
    ] {
        let mut best = f64::MAX;
        for _ in 0..rounds {
            let t = Instant::now();
            std::hint::black_box(f());
            best = best.min(t.elapsed().as_secs_f64());
        }
        println!(
            "{name:>10}: {:7.1} ms  ({:.1} ns/literal)",
            best * 1e3,
            best * 1e9 / n as f64
        );
    }
}
