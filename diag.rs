fn main() {
    let mut v = Vec::new();
    for i in 0..5000 {
        v.extend_from_slice(format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes());
    }
    let t = v;
    println!("input {} bytes", t.len());
    
    use implode_core::pipeline::generic::*;
    use implode_core::{Mode, dict::Dictionary};
    let p = GenericTextBinaryPipeline::new(0);
    for m in [Mode::Fast, Mode::Balanced, Mode::Neutron] {
        let r = p.compress_chunk(&t, &Dictionary::default(), m, t.len()).unwrap();
        let s = &r.stats;
        println!("{:?}: {} bytes ({:.2}x)  lit={} match={} rep={} ldm={}  litB={} matchB={} repB={} ldmB={} offB={}",
            m, r.payload.len(), t.len() as f64 / r.payload.len() as f64,
            s.literals, s.matches, s.rep_matches, s.ldm_matches,
            s.literal_bytes, s.matched_bytes, s.ldm_bytes, s.offset_bits);
    }
}