#![no_main]
//! Container reader: `implode_core::parallel::decompress` must always return - `Ok` or `Err`,
//! never a panic, an abort, a hang, or an allocation that follows a size field in the input.
//!
//! The oracle is the single-thread/multi-thread agreement: the same bytes must decode to the
//! same output whether the decoder uses one worker (which turns the metadata split on, see
//! `docs/FORMAT.md` and BENCHMARKS.md 2026-10-18 (2)) or several. That catches both a decoder
//! that returns `Ok` on garbage and a split that diverges from the inline loop.

use implode_core::parallel::{decompress, DecompressOptions};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let single = decompress(data, &DecompressOptions { threads: 1, ..Default::default() });
    let Ok((one, stats)) = single else {
        return;
    };
    let many = decompress(data, &DecompressOptions { threads: 4, ..Default::default() });
    match many {
        Ok((several, stats_many)) => {
            assert_eq!(one, several, "single- and multi-thread decode disagree");
            assert_eq!(stats.literals, stats_many.literals);
            assert_eq!(stats.matches, stats_many.matches);
        }
        Err(e) => panic!("single-thread decode accepted input the parallel one rejects: {e}"),
    }
});
