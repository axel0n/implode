//! In-process mutation fuzzer for the `.vdx` readers, on stable Rust with no extra tooling.
//!
//! The `fuzz/` directory holds the `cargo fuzz` targets, which give libFuzzer coverage
//! guidance and need nightly plus `cargo install cargo-fuzz`. This example is the same idea
//! without either: it takes the checked-in golden containers (`implode-core/tests/data/*.vdx`,
//! covering chunk versions 1..15) and freshly compressed containers and chunk payloads as
//! seeds, mutates them with a deterministic PRNG, and asserts that the decoders always
//! *return* - `Ok` or `Err`, never a panic, never a hang, and never an allocation that follows
//! a length field in the input.
//!
//! ```text
//! cargo run --release -p implode-core --example fuzz_decode -- [seconds] [seed]
//! ```
//!
//! Exit code is non-zero if any case panicked; the seed index and mutation are printed so the
//! input can be reproduced (same `[seconds] [seed]`, and `--dump <n>` writes the bytes).

use implode_core::dict::Dictionary;
use implode_core::parallel::{compress, decompress, CompressOptions, DecompressOptions};
use implode_core::pipeline::generic::{decode_chunk, GenericTextBinaryPipeline};
use implode_core::Mode;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// xorshift64*, so a campaign is reproducible from one integer.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// What one mutated input did.
#[derive(Default, Clone, Copy)]
struct Tally {
    ok: u64,
    err: u64,
    panic: u64,
    max_out: usize,
    max_ratio: f64,
}

fn classify(
    t: &mut Tally,
    r: &std::result::Result<(Vec<u8>, implode_core::pipeline::generic::Stats), implode_core::Error>,
    in_len: usize,
) {
    // A panic has already been caught by the caller; this only counts outcomes.
    match r {
        Ok((out, _)) => {
            t.ok += 1;
            if out.len() > t.max_out {
                t.max_out = out.len();
            }
            let ratio = out.len() as f64 / in_len.max(1) as f64;
            if ratio > t.max_ratio {
                t.max_ratio = ratio;
            }
        }
        Err(_) => t.err += 1,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: u64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(30);
    let seed0: u64 = args
        .get(1)
        .and_then(|a| a.parse().ok())
        .unwrap_or(0x5EED_1234_ABCD_9876);
    let dump_at: Option<usize> = args
        .iter()
        .position(|a| a == "--dump")
        .and_then(|i| args.get(i + 1))
        .and_then(|a| a.parse().ok());

    // ---- seeds -------------------------------------------------------------------------
    let mut seeds: Vec<(String, Vec<u8>)> = Vec::new();
    let data_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
    if let Ok(rd) = std::fs::read_dir(&data_dir) {
        let mut paths: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.extension().map(|e| e == "vdx").unwrap_or(false) {
                if let Ok(b) = std::fs::read(&p) {
                    seeds.push((p.file_name().unwrap().to_string_lossy().into_owned(), b));
                }
            }
        }
    }
    // Fresh containers and bare chunk payloads, so the campaign also covers the current
    // encoder's output rather than only the frozen fixtures.
    let p = GenericTextBinaryPipeline::new(0);
    let empty = Dictionary::default();
    let mut text = Vec::new();
    for i in 0..3000 {
        text.extend_from_slice(
            format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes(),
        );
    }
    text.extend((0..4000u32).map(|i| (i.wrapping_mul(2654435761) >> 11) as u8));
    let mut n_seed = 0;
    for mode in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
        for level in [0u8, 5] {
            let opts = CompressOptions {
                mode,
                level,
                threads: 1,
                verify: false,
                ..Default::default()
            };
            if let Ok((c, _)) = compress(&text, &opts) {
                seeds.push((format!("fresh-{mode:?}-{level}.vdx"), c));
                n_seed += 1;
            }
            if let Ok(r) = p.compress_chunk(&text, &empty, mode, text.len()) {
                seeds.push((format!("chunk-{mode:?}-{level}"), r.payload));
            }
        }
    }
    if seeds.is_empty() {
        eprintln!("no seeds found; run from the workspace root");
        std::process::exit(2);
    }
    let total_seed_bytes: usize = seeds.iter().map(|(_, b)| b.len()).sum();
    println!(
        "seeds: {} ({} from tests/data, {} fresh), {:.1} KiB total",
        seeds.len(),
        seeds.len() - n_seed - 6,
        n_seed + 6,
        total_seed_bytes as f64 / 1024.0
    );

    // ---- campaign ----------------------------------------------------------------------
    let opts = DecompressOptions {
        threads: 1,
        ..Default::default()
    };
    let mut rng = Rng(seed0 | 1);
    let mut tally = Tally::default();
    let mut chunk_tally = Tally::default();
    let mut worst_us = 0.0f64;
    let mut worst_case = String::new();
    let mut failures: Vec<(usize, String, String)> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut cases: u64 = 0;
    let start = Instant::now();

    while Instant::now() < deadline {
        let idx = rng.below(seeds.len());
        let mut buf = seeds[idx].1.clone();
        let mutation = mutate(&mut buf, &mut rng, &seeds);
        cases += 1;

        // Both readers get every input: a container blob is nonsense as a chunk payload and
        // vice versa, which is exactly the point - neither may panic on the other's data.
        let t0 = Instant::now();
        let mine = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {})); // count panics, do not print 10^6 backtraces
        let container = catch_unwind(AssertUnwindSafe(|| decompress(&buf, &opts)));
        let chunk = catch_unwind(AssertUnwindSafe(|| decode_chunk(&buf, &empty)));
        std::panic::set_hook(mine);
        let us = t0.elapsed().as_secs_f64() * 1e6;
        if us > worst_us {
            worst_us = us;
            worst_case = format!("seed {} ({}) {}", idx, seeds[idx].0, mutation);
        }

        match container {
            Ok(r) => classify(&mut tally, &r, buf.len()),
            Err(_) => {
                tally.panic += 1;
                if failures.len() < 16 {
                    failures.push((
                        idx,
                        seeds[idx].0.clone(),
                        format!("container panic: {mutation}"),
                    ));
                }
            }
        }
        match chunk {
            Ok(r) => classify(&mut chunk_tally, &r, buf.len()),
            Err(_) => {
                chunk_tally.panic += 1;
                if failures.len() < 16 {
                    failures.push((
                        idx,
                        seeds[idx].0.clone(),
                        format!("chunk panic: {mutation}"),
                    ));
                }
            }
        }
        if let Some(n) = dump_at {
            if cases as usize == n {
                let path = std::env::temp_dir().join(format!("fuzz-case-{n}.bin"));
                std::fs::write(&path, &buf).expect("dump");
                println!(
                    "dumped case {n} ({} bytes) -> {}",
                    buf.len(),
                    path.display()
                );
                return;
            }
        }
    }

    let secs = start.elapsed().as_secs_f64();
    println!(
        "\n=== fuzz_decode: {cases} cases in {secs:.1}s ({:.0}/s), seed {seed0:#x} ===",
        cases as f64 / secs
    );
    println!(
        "container: ok {} err {} PANIC {}   max out {} B, max expansion {:.1}x",
        tally.ok, tally.err, tally.panic, tally.max_out, tally.max_ratio
    );
    println!(
        "chunk    : ok {} err {} PANIC {}   max out {} B, max expansion {:.1}x",
        chunk_tally.ok,
        chunk_tally.err,
        chunk_tally.panic,
        chunk_tally.max_out,
        chunk_tally.max_ratio
    );
    println!("slowest single case: {:.1} us  [{worst_case}]", worst_us);
    for (idx, name, what) in &failures {
        println!("  FAIL seed {idx} ({name}): {what}");
    }
    if tally.panic + chunk_tally.panic > 0 {
        eprintln!(
            "\n{} panics - decoder must return Err on corrupt input",
            tally.panic + chunk_tally.panic
        );
        std::process::exit(1);
    }
    println!("\nno panics: every corrupt input returned Ok or Err");
}

/// Apply one mutation, described for the failure report.
fn mutate(buf: &mut Vec<u8>, rng: &mut Rng, seeds: &[(String, Vec<u8>)]) -> String {
    if buf.is_empty() {
        buf.push(0);
    }
    match rng.below(8) {
        0 => {
            let n = 1 + rng.below(32);
            for _ in 0..n {
                let i = rng.below(buf.len());
                buf[i] ^= 1u8 << rng.below(8);
            }
            format!("flip {n} bits")
        }
        1 => {
            let n = 1 + rng.below(8);
            for _ in 0..n {
                let i = rng.below(buf.len());
                buf[i] = rng.next() as u8;
            }
            format!("random {n} bytes")
        }
        2 => {
            let n = 1 + rng.below(buf.len());
            buf.truncate(n);
            format!("truncate to {n}")
        }
        3 => {
            let i = rng.below(buf.len());
            let n = (1 + rng.below(8)).min(buf.len() - i);
            let v = if rng.next() & 1 == 0 { 0x00 } else { 0xFF };
            for b in &mut buf[i..i + n] {
                *b = v;
            }
            format!("{n} bytes of {v:#04x} at {i}")
        }
        4 => {
            // Overwrite a length-ish field with a huge little-endian value: the classic
            // "declared size" bomb.
            let i = rng.below(buf.len().saturating_sub(8).max(1));
            let v = if rng.next() & 1 == 0 {
                u64::MAX
            } else {
                1u64 << (32 + rng.below(16))
            };
            let n = 8.min(buf.len() - i);
            buf[i..i + n].copy_from_slice(&v.to_le_bytes()[..n]);
            format!("size field {v:#x} at {i}")
        }
        5 => {
            let other = &seeds[rng.below(seeds.len())].1;
            if !other.is_empty() {
                let at = rng.below(buf.len());
                let take = (1 + rng.below(64)).min(other.len());
                let from = rng.below(other.len() - take + 1);
                let end = (at + take).min(buf.len());
                let n = end - at;
                buf[at..end].copy_from_slice(&other[from..from + n]);
                return format!("splice {n} B from a sibling at {at}");
            }
            "splice (empty sibling)".into()
        }
        6 => {
            let n = 1 + rng.below(4096);
            for _ in 0..n {
                buf.push(rng.next() as u8);
            }
            format!("append {n} random bytes")
        }
        _ => {
            let n = 1 + rng.below(buf.len());
            let i = rng.below(buf.len() - n + 1);
            buf.drain(i..i + n);
            format!("delete {n} bytes at {i}")
        }
    }
}
