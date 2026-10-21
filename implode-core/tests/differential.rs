//! The `cargo test` slice of the differential sweep.
//!
//! `examples/diff_sweep.rs` is the full T0/T1 matrix; it takes minutes and is run
//! on purpose. This is the subset that is cheap enough to run on every `cargo
//! test`: every mode at the small sizes, and a handful of cells at the sizes
//! where the chunk plan changes.
//!
//! The encoder regression that 0.4.0 shipped was invisible to size checks and to
//! any caller that did not decode the output, so every cell here ends with a
//! byte-for-byte comparison.

use implode_core::difftest::{check_buffer, check_stream, synthetic, Pattern};
use implode_core::Mode;

/// Every mode and thread setting, at sizes where an encode is milliseconds even
/// in a debug build. Max at 100 KB already costs seconds per cell in a debug
/// build, so it is limited to the kilobyte sizes here and covered by the T1
/// sweep at the larger ones.
#[test]
fn small_inputs_roundtrip_in_every_mode() {
    for pattern in Pattern::ALL {
        for len in [0usize, 1, 1023, 1024, 100_000] {
            let data = synthetic(pattern, len);
            for mode in Mode::ALL {
                if mode == Mode::Neutron && len > 1024 {
                    continue;
                }
                let level = if mode == Mode::Neutron { 2 } else { 0 };
                for threads in [1usize, 4, 0] {
                    check_buffer(&data, mode, level, threads).unwrap_or_else(|e| {
                        panic!(
                            "{} bytes of {} failed: {mode:?} L{level} -j{threads}: {e}",
                            len,
                            pattern.name()
                        )
                    });
                }
            }
        }
    }
}

/// A megabyte is still a single chunk, but it has sixteen 64 KiB windows, so it
/// crosses the boundary handling that 0.4.0 got wrong. Max is left to the T1
/// sweep: it is two orders of magnitude slower in a debug build.
#[test]
fn megabyte_roundtrips_at_every_thread_count() {
    let data = synthetic(Pattern::Text, 1 << 20);
    for (mode, threads) in [
        (Mode::Fast, 1usize),
        (Mode::Fast, 4),
        (Mode::Fast, 0),
        (Mode::Balanced, 1),
        (Mode::Balanced, 4),
        (Mode::Balanced, 0),
    ] {
        check_buffer(&data, mode, 0, threads).unwrap();
    }
}

/// The streaming path with a declared input length must produce the same bytes
/// as the buffer API and decode identically; it is the path an archiver uses.
#[test]
fn streaming_roundtrips_and_matches_the_buffer_api() {
    let data = synthetic(Pattern::Runs, 1 << 20);
    for threads in [1usize, 4, 0] {
        check_stream(&data, Mode::Balanced, 0, threads).unwrap();
        check_stream(&data, Mode::Fast, 0, threads).unwrap();
    }
}

/// Just above `PARALLEL_THRESHOLD`: the input splits into chunks, which is where
/// a chunk-local state mistake stops being a single-chunk mistake.
#[test]
fn just_past_the_parallel_threshold_roundtrips() {
    let data = synthetic(Pattern::Text, 4_300_000);
    for threads in [1usize, 4, 0] {
        check_buffer(&data, Mode::Balanced, 0, threads).unwrap();
    }
}
