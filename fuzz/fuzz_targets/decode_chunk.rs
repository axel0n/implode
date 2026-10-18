#![no_main]
//! Chunk decoder: `decode_chunk` on arbitrary bytes must always return, and the metadata
//! split (`decode_chunk_with(.., true)`) must agree with the inline loop on every input -
//! valid, truncated, or garbage. The two paths share the flag/length/offset decoders and
//! differ only in who runs them, so any disagreement is a bug in the split.

use implode_core::dict::Dictionary;
use implode_core::pipeline::generic::{decode_chunk, decode_chunk_with};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let dict = Dictionary::default();
    let inline = decode_chunk(data, &dict);
    let split = decode_chunk_with(data, &dict, true);
    match (inline, split) {
        (Ok((a, sa)), Ok((b, sb))) => {
            assert_eq!(a, b, "split decode produced different bytes");
            assert_eq!(sa, sb, "split decode produced different stats");
        }
        (Err(_), Err(_)) => {}
        (Ok(_), Err(e)) => panic!("split decode rejected what the inline loop accepted: {e}"),
        (Err(e), Ok(_)) => panic!("split decode accepted what the inline loop rejected: {e}"),
    }
});
