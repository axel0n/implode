//! Cheap trial-based mode selection for packed folders.
//!
//! A folder is not one data type. A 3D project can be mostly one large binary
//! blend file, while a notes folder is text. Neutron is the safe default, but
//! byte-plane wins by a large margin on float-heavy binary data, and Balanced
//! is often better on prose. Rather than make the user choose for every
//! folder, trial a small sample of the packed bundle and use the winner for
//! the real run. Explicit `--mode` always wins; this is only for the default.

use implode_core::parallel::{self, CompressOptions};
use implode_core::Mode;

/// Pick a mode for a default (`Neutron`) bundle compression.
///
/// The trial is intentionally bounded: it never looks at more than 1 MiB and
/// skips inputs small enough that the trial would cost more than the run.
pub fn choose_bundle_mode(payload: &[u8], requested: Mode) -> Mode {
    if requested != Mode::Neutron || payload.len() < (8 << 20) {
        return requested;
    }
    let sample = sample_bytes(payload, 1 << 20);
    let mut best = requested;
    let mut best_size = usize::MAX;
    for mode in [Mode::Neutron, Mode::Balanced, Mode::BytePlane4] {
        let level = match mode {
            Mode::Neutron => 4,
            Mode::Balanced => 2,
            _ => 0,
        };
        let mut options = CompressOptions::new(mode, level);
        options.verify = false;
        options.threads = 0;
        options.name.clear();
        if let Ok((file, _)) = parallel::compress(&sample, &options) {
            if file.len() < best_size {
                best_size = file.len();
                best = mode;
            }
        }
    }
    best
}

fn sample_bytes(payload: &[u8], limit: usize) -> Vec<u8> {
    if payload.len() <= limit {
        return payload.to_vec();
    }
    let half = limit / 2;
    let middle = (payload.len() - half) / 2;
    let mut sample = Vec::with_capacity(limit);
    sample.extend_from_slice(&payload[..half]);
    sample.extend_from_slice(&payload[middle..middle + half]);
    sample
}
