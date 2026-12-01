//! Trie each candidate filter on a file and print the resulting chunk size, so a
//! content-aware selector can be built on measured winners rather than guesses.
//!
//! Usage: `cargo run --release --example filter_trial -- <file>`

use implode_core::dict::Dictionary;
use implode_core::filters::Filter;
use implode_core::pipeline::generic::GenericTextBinaryPipeline;
use implode_core::Mode;

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "corpus/text/all.bin".into());
    let data = std::fs::read(&path).expect("read file");
    let dict = Dictionary::load(0, &[]).unwrap();
    let pipe = GenericTextBinaryPipeline::new(0);

    let mut candidates: Vec<(String, Filter)> = vec![
        ("None".into(), Filter::None),
        ("Delta1".into(), Filter::Delta(1)),
        ("Delta2".into(), Filter::Delta(2)),
        ("Delta4".into(), Filter::Delta(4)),
        ("Delta8".into(), Filter::Delta(8)),
        ("Delta12".into(), Filter::Delta(12)),
        ("Delta16".into(), Filter::Delta(16)),
    ];
    if let Some(f) = implode_core::filters::transpose_filter(&data, 8) {
        candidates.push(("Transpose8".into(), f));
    }
    if let Some(f) = implode_core::filters::transpose_filter(&data, 4) {
        candidates.push(("Transpose4".into(), f));
    }

    let mut rows = Vec::new();
    for (name, filter) in candidates {
        // A filter whose undo cannot reproduce the input is not a candidate.
        match filter.undo(&filter.apply(&data)) {
            Ok(back) if back == data => {}
            _ => continue,
        }
        let r = pipe
            .compress_chunk_with(&data, &dict, Mode::Balanced, data.len(), filter)
            .expect("compress");
        rows.push((name, r.payload.len()));
    }

    // Case-fold experiment: lowercase A-Z, move case bits to a packed side stream.
    {
        let mut low = data.clone();
        let mut bits: Vec<u8> = Vec::with_capacity(data.len() / 8 + 1);
        let mut acc: u8 = 0;
        let mut n: u8 = 0;
        for b in low.iter_mut() {
            if b.is_ascii_uppercase() {
                *b += 32;
                acc |= 1 << n;
            } else if !b.is_ascii_lowercase() {
                continue;
            }
            n += 1;
            if n == 8 {
                bits.push(acc);
                acc = 0;
                n = 0;
            }
        }
        if n > 0 {
            bits.push(acc);
        }
        let case_len = bits.len();
        low.extend_from_slice(&bits);
        let r = pipe
            .compress_chunk_with(&low, &dict, Mode::Balanced, low.len(), Filter::None)
            .expect("compress");
        // Account for the original length: the decoder restores `data.len()` bytes.
        rows.push((format!("CaseFold(+{case_len}B)"), r.payload.len()));
    }

    let best = rows.iter().map(|(_, n)| *n).min().unwrap();
    for (name, n) in &rows {
        let mark = if *n == best { " <= best" } else { "" };
        println!(
            "{name:12} {n:>9}  ({:.4}){mark}",
            *n as f64 / data.len() as f64
        );
    }
    println!("{}: {} bytes", path, data.len());
}
