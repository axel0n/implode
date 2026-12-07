use implode_core::difftest::{check_buffer, check_stream, synthetic, Pattern};
use implode_core::Mode;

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

#[test]
fn streaming_roundtrips_and_matches_the_buffer_api() {
    let data = synthetic(Pattern::Runs, 1 << 20);
    for threads in [1usize, 4, 0] {
        check_stream(&data, Mode::Balanced, 0, threads).unwrap();
        check_stream(&data, Mode::Fast, 0, threads).unwrap();
    }
}

#[test]
fn just_past_the_parallel_threshold_roundtrips() {
    let data = synthetic(Pattern::Text, 4_300_000);
    for threads in [1usize, 4, 0] {
        check_buffer(&data, Mode::Balanced, 0, threads).unwrap();
    }
}
