#![no_main]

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
