fn main() {
    let mut v = Vec::new();
    for i in 0..1000 {
        v.extend_from_slice(format!("line {i}: the quick brown fox jumps over the lazy dog\n").as_bytes());
    }
    let t = v;
    println!("input {} bytes", t.len());
    
    use implode_core::lz::matcher::{MatchFinder, Config};
    use implode_core::Mode;
    let cfg = Config::for_mode(Mode::Neutron, 0);
    let mut mf = MatchFinder::new(&t, 0, t.len(), cfg);
    mf.prime_dictionary();
    for i in 0..100 {
        mf.advance(i);
    }
    let cands = mf.candidates(100, 10);
    println!("candidates at pos 100:");
    for m in cands {
        println!("  off={} len={}", m.offset, m.len);
    }
}