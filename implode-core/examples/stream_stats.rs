//! Print the coded-stream byte breakdown for a file, to target modelling work.
//!
//! Usage: `cargo run --release --example stream_stats -- <file> [mode]`

use implode_core::dict::Dictionary;
use implode_core::pipeline::generic::GenericTextBinaryPipeline;
use implode_core::Mode;

fn main() {
    let path = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "corpus/text/all.bin".into());
    let mode = match std::env::args().nth(2).as_deref() {
        Some("fast") => Mode::Fast,
        Some("neutron") => Mode::Neutron,
        _ => Mode::Balanced,
    };
    let data = std::fs::read(&path).expect("read file");
    let dict = Dictionary::load(0, &[]).unwrap(); // no dict (benchmark shape)
    let pipe = GenericTextBinaryPipeline::new(4);
    let r = pipe
        .compress_chunk(&data, &dict, mode, data.len())
        .expect("compress");
    let s = &r.stats;
    let total = r.payload.len() as f64;
    let pct = |v: u64| 100.0 * v as f64 / total;
    println!(
        "{path} mode={mode:?} payload={} ratio={:.4}",
        r.payload.len(),
        total / data.len() as f64
    );
    println!("  flag  {:>9} ({:4.1}%)", s.stream_flag, pct(s.stream_flag));
    println!("  lit   {:>9} ({:4.1}%)", s.stream_lit, pct(s.stream_lit));
    println!("  len   {:>9} ({:4.1}%)", s.stream_len, pct(s.stream_len));
    println!("  rep   {:>9} ({:4.1}%)", s.stream_rep, pct(s.stream_rep));
    println!("  off   {:>9} ({:4.1}%)", s.stream_off, pct(s.stream_off));
    println!("  low   {:>9} ({:4.1}%)", s.stream_low, pct(s.stream_low));
    println!("  bits  {:>9} ({:4.1}%)", s.stream_bits, pct(s.stream_bits));
    // Entropy of the offset low nibbles (OFF_LOW_BITS = 4 raw bits per match), to see how
    // far from the 4-bit floor the raw bits stream is.
    let tot: u64 = s.off_low_hist.iter().sum();
    if tot > 0 {
        let h: f64 = s
            .off_low_hist
            .iter()
            .filter(|&&c| c > 0)
            .map(|&c| {
                let p = c as f64 / tot as f64;
                -p * p.log2()
            })
            .sum();
        println!("  off_low entropy {h:.4} bits/sym (raw 4.0; n={tot})");
    }
    println!(
        "  seqs={} lits={} matches={}",
        s.literals + s.matches,
        s.literals,
        s.matches
    );
}
