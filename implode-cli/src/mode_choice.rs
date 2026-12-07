use implode_core::parallel::{self, CompressOptions};
use implode_core::Mode;

pub fn choose_bundle_mode(payload: &[u8], requested: Mode) -> Mode {
    if requested != Mode::Neutron || payload.len() < (8 << 20) {
        return requested;
    }
    let sample = sample_bytes(payload, 1 << 20);
    let mut best = requested;
    let mut best_size = usize::MAX;
    for mode in [Mode::Neutron, Mode::Balanced, Mode::BytePlane4] {
        let level = match mode {
            Mode::Neutron => 2,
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
