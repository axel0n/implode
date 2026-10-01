//! Byte-delta and predictive filters.
//!
//! # Why these exist even though the text pipeline does not use them
//!
//! Sibling data is common in media, and generic LZ handles it badly:
//!
//! * **Audio PCM**: successive samples of a smooth waveform are close, so
//!   `s[i] - s[i-1]` is small and usually fits in a few bits. Filtering first turns
//!   ~16 bits/sample into ~6, and rANS then codes the small residuals for a fraction of
//!   the size.
//! * **3D models (glTF)**: vertex/index buffers and especially animation tracks are runs
//!   of slowly varying values. Delta of distance 4 (one float) and delta of distance 12
//!   (one `vec3`) are both worth trying.
//! * **Video frame deltas**: difference against the previous frame.
//! * **Structured text**: rarely helps, which is why the text pipeline leaves it off.
//!
//! Building and measuring this now means the audio/model pipelines added next phase are
//! one `Filter` enum away from working, instead of a rework of the container.
//!
//! # Contract
//!
//! A filter is a *byte-level* transform over the chunk payload, applied **after**
//! entropy-coded token streams are produced conceptually and **before** compression —
//! concretely, the generic pipeline runs it over the raw input and the decoder runs the
//! inverse over the reconstructed output. Filters are recorded in the container
//! ([`crate::format::flag::FILTER_DELTA`]) so the decoder knows to undo them.
//!
//! The first `distance` bytes are always passed through untouched: they have no
//! predecessor to difference against.

/// Which pre-filter (if any) a pipeline applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    /// No transform. The default everywhere in v0.1.
    #[default]
    None,
    /// `out[i] = in[i] - in[i-distance]`, wrapping. `distance == 1` is a plain
    /// byte delta. Use for PCM, animation curves, index/vertex buffers.
    Delta(u32),
    /// Left-pad ASCII digit runs with spaces to a fixed width (idea 82).
    ///
    /// Variable-width numbers (line numbers, counters, ids) shift every later
    /// byte, so no two lines share an offset and LZ either misses or pays far
    /// distances. Padding every run to `width` aligns all lines to a constant
    /// stride: the padding matches trivially and the digits match at one fixed
    /// repeat distance. Runs LONGER than `width` pass through raw; the marker is
    /// `0xFF` (escaped as `0xFF 0x00`).
    Numbers(u32),
}

impl Filter {
    /// Is this the identity transform?
    #[inline]
    pub fn is_none(&self) -> bool {
        matches!(self, Filter::None)
    }

    /// Distance in bytes, `0` for [`Filter::None`].
    ///
    /// Delta-specific; other filters report 0.
    #[inline]
    pub fn distance(&self) -> u32 {
        match self {
            Filter::None => 0,
            Filter::Delta(d) => *d,
            Filter::Numbers(_) => 0,
        }
    }

    /// The container flag bits describing this filter.
    pub fn flag_bits(&self) -> u8 {
        use crate::format::flag;
        match self {
            Filter::None => 0,
            Filter::Delta(1) => flag::FILTER_DELTA,
            Filter::Delta(_) => flag::FILTER_DELTA | flag::FILTER_DELTA_N,
            Filter::Numbers(_) => flag::FILTER_NUMBERS,
        }
    }

    /// Recover a filter from container flag bits.
    ///
    /// The distance itself is *not* in the header flags: it lives at the front of the
    /// chunk payload (see [`write_filter_header`] / [`read_filter_header`]) so that a
    /// future filter can carry its own parameters without another header bit.
    pub fn from_flags(flags: u8) -> Option<Filter> {
        use crate::format::flag;
        if flags & flag::FILTER_DELTA == 0 {
            None
        } else {
            Some(Filter::Delta(if flags & flag::FILTER_DELTA_N != 0 { 0 } else { 1 }))
        }
    }

    /// Apply the filter.
    ///
    /// The contract is `undo(apply(x)) == x` for every input `x` and every distance.
    pub fn apply(&self, data: &[u8]) -> Vec<u8> {
        match *self {
            Filter::None => data.to_vec(),
            Filter::Delta(d) => apply_delta(data, d as usize),
            Filter::Numbers(w) => apply_numbers(data, w as usize),
        }
    }

    /// Invert the filter. The exact inverse of [`Filter::apply`].
    ///
    /// Fallible because decode input is untrusted: a corrupt marker structure
    /// (numbers filter) must be an error, never silent garbage. Delta undo is
    /// total (wrapping arithmetic) and only fails on programmer error.
    pub fn undo(&self, data: &[u8]) -> crate::Result<Vec<u8>> {
        match *self {
            Filter::None => Ok(data.to_vec()),
            Filter::Delta(d) => Ok(undo_delta(data, d as usize)),
            Filter::Numbers(w) => undo_numbers(data, w as usize),
        }
    }
}

/// Serialise the filter's own parameters (currently just the delta distance) as a varint.
pub fn write_filter_header(f: Filter, out: &mut Vec<u8>) {
    match f {
        Filter::None => out.push(0),
        Filter::Delta(d) => {
            out.push(1);
            put_u32_varint(out, d);
        }
        Filter::Numbers(w) => {
            out.push(2);
            put_u32_varint(out, w);
        }
    }
}

/// One varint writer for both filter tags (delta distance, numbers width).
fn put_u32_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Read one varint, shared by both filter tags.
fn get_u32_varint(b: &[u8], i: &mut usize, what: &'static str) -> crate::Result<u32> {
    let mut v: u32 = 0;
    let mut shift = 0u32;
    loop {
        if *i >= b.len() {
            return Err(crate::format_err(format!("truncated {what} varint")));
        }
        let byte = b[*i];
        *i += 1;
        v |= ((byte & 0x7f) as u32) << shift;
        if byte & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 28 {
            return Err(crate::format_err(format!("{what} varint too long")));
        }
    }
    Ok(v)
}

/// Inverse of [`write_filter_header`].
pub fn read_filter_header(b: &[u8]) -> crate::Result<(Filter, &[u8])> {
    if b.is_empty() {
        return Err(crate::format_err("chunk is missing its filter header"));
    }
    match b[0] {
        0 => Ok((Filter::None, &b[1..])),
        1 => {
            let mut i = 1usize;
            let v = get_u32_varint(b, &mut i, "delta distance")?;
            if v == 0 {
                return Err(crate::format_err("delta distance must be >= 1"));
            }
            Ok((Filter::Delta(v), &b[i..]))
        }
        2 => {
            let mut i = 1usize;
            let w = get_u32_varint(b, &mut i, "numbers width")?;
            if w == 0 || w > 255 {
                return Err(crate::format_err("numbers width out of range"));
            }
            Ok((Filter::Numbers(w), &b[i..]))
        }
        other => Err(crate::format_err(format!("unknown filter tag {other}"))),
    }
}

/// `out[i] = data[i] - data[i-d]` for `i >= d`, first `d` bytes copied.
#[inline]
fn apply_delta(data: &[u8], d: usize) -> Vec<u8> {
    if d == 0 || d >= data.len() {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..d]);
    for i in d..data.len() {
        out.push(data[i].wrapping_sub(data[i - d]));
    }
    out
}

/// Marker introducing a padded number field (idea 82). A raw marker byte in the
/// input escapes as `[0xFF, 0x00]`; anything else after `0xFF` is a padded field.
const NUMBERS_MARKER: u8 = 0xFF;

/// Pad ASCII digit runs with spaces to `width` (idea 82).
///
/// Runs LONGER than `width` and non-digit bytes pass through untouched; runs of
/// length `width` or less become `[0xFF][spaces][digits]` totalling `1 + width`
/// bytes. Padding the at-width runs too (not just the shorter ones) is load
/// bearing: it puts the marker on EVERY padded field, so all lines share one
/// fixed stride instead of splitting into marked/unmarked widths (measured:
/// padding only `< width` gives −5%, `<= width` gives −49% on line data).
/// Zero-length widths and empty inputs are identity (defensive: the gate never
/// emits them, but the transform must still be total).
#[inline]
fn apply_numbers(data: &[u8], width: usize) -> Vec<u8> {
    if width == 0 || data.is_empty() {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + data.len() / 8);
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if b == NUMBERS_MARKER {
            out.push(NUMBERS_MARKER);
            out.push(0x00);
            i += 1;
        } else if b.is_ascii_digit() {
            let mut j = i + 1;
            while j < data.len() && data[j].is_ascii_digit() {
                j += 1;
            }
            let len = j - i;
            if len <= width {
                out.push(NUMBERS_MARKER);
                for _ in 0..width - len {
                    out.push(b' ');
                }
                out.extend_from_slice(&data[i..j]);
            } else {
                out.extend_from_slice(&data[i..j]);
            }
            i = j;
        } else {
            out.push(b);
            i += 1;
        }
    }
    out
}

/// Inverse of [`apply_numbers`]: strict, returning an error on corrupt markers.
///
/// A corrupt file must fail loudly, never decode to silent garbage: every
/// marker anomaly (truncated marker/field, field that is not spaces-then-
/// digits, all-spaces field the encoder never emits) is an error.
fn undo_numbers(data: &[u8], width: usize) -> crate::Result<Vec<u8>> {
    if width == 0 {
        return Err(crate::format_err("numbers width must be >= 1"));
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if b != NUMBERS_MARKER {
            out.push(b);
            i += 1;
            continue;
        }
        // Marker: escape or padded field.
        i += 1;
        if i >= data.len() {
            return Err(crate::format_err("truncated numbers marker"));
        }
        if data[i] == 0x00 {
            out.push(NUMBERS_MARKER);
            i += 1;
            continue;
        }
        // Padded field: exactly `width` bytes, some spaces then 1+ digits.
        if data.len() - i < width {
            return Err(crate::format_err("truncated numbers field"));
        }
        let field = &data[i..i + width];
        let digits = field.iter().position(|&c| c != b' ');
        match digits {
            Some(k) => {
                if !field[k..].iter().all(|c| c.is_ascii_digit()) {
                    return Err(crate::format_err("numbers field is not spaces-then-digits"));
                }
                out.extend_from_slice(&field[k..]);
            }
            // All spaces: a zero-length run, which the encoder never emits
            // (runs have ≥1 digit) — corruption, not an empty number.
            None => return Err(crate::format_err("numbers field has no digits")),
        }
        i += width;
    }
    Ok(out)
}

/// Inverse of [`apply_delta`].
///
/// The accumulator has to be the *reconstructed* output, not the input. Reading
/// `data[i - d]` looks equivalent and is right for the first `d` positions, where the
/// delta left the bytes untouched — but from `i == 2d` on, `data[i-d]` is a residual
/// rather than a sample, and the reconstruction silently diverges. That is exactly the
/// kind of bug that passes a "smooth ramp" test and fails on real audio, so the loop is
/// written to index `out` explicitly.
#[inline]
fn undo_delta(data: &[u8], d: usize) -> Vec<u8> {
    if d == 0 || d >= data.len() {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..d]);
    for i in d..data.len() {
        out.push(data[i].wrapping_add(out[i - d]));
    }
    out
}

/// Choose a delta distance for a payload by measuring which one compresses smallest.
///
/// Cheap heuristic used by future media pipelines and available for experiments now:
/// try each candidate distance, delta it, and pick the candidate whose delta output has
/// the most repeated 4-grams (a cheap proxy for "LZ will find structure here").
///
/// `TODO(vNext)`: the honest version is to delta *and* LZ each candidate and compare
/// final sizes. That is what the `bench` harness does by hand for the tuning table in
/// `BENCHMARKS.md`; wiring it in per-chunk would be too slow for interactive use.
pub fn best_delta_distance(data: &[u8], candidates: &[usize]) -> usize {
    if candidates.is_empty() {
        return 0;
    }
    let mut best = candidates[0];
    let mut best_score = u64::MAX;
    for &d in candidates {
        if d == 0 || d >= data.len() {
            continue;
        }
        let delta = apply_delta(data, d);
        // Count duplicate 4-grams: more repetition => more matchable structure.
        let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut dupes = 0u64;
        for w in delta.windows(4).step_by(1).take(1 << 18) {
            let k = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
            if !seen.insert(k) {
                dupes += 1;
            }
        }
        // Fewer distinct bytes after delta is the better signal; break ties toward a
        // smaller distance (cheaper to index, less header noise).
        let distinct = {
            let mut bits = [false; 256];
            for &b in &delta[..delta.len().min(1 << 16)] {
                bits[b as usize] = true;
            }
            bits.iter().filter(|x| **x).count()
        };
        let score = (distinct as u64) << 32 | u64::MAX - dupes.min(u64::MAX);
        if score < best_score {
            best_score = score;
            best = d;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_round_trips_for_all_distances() {
        let data: Vec<u8> = (0..1000u32).map(|i| ((i * 7) % 256) as u8).collect();
        for d in 1..300 {
            let f = Filter::Delta(d);
            let t = f.apply(&data);
            assert_eq!(t.len(), data.len());
            assert_eq!(f.undo(&t).unwrap(), data, "distance {d} did not round trip");
        }
    }

    #[test]
    fn delta_is_identity_when_distance_exceeds_input() {
        let f = Filter::Delta(100);
        let data = b"short".to_vec();
        assert_eq!(f.apply(&data), data);
        assert_eq!(f.undo(&data).unwrap(), data);
    }

    #[test]
    fn delta_actually_shrinks_entropy_for_smooth_data() {
        // A slow ramp: raw values are spread, deltas are all 1.
        let data: Vec<u8> = (0..=255u8).collect();
        let t = Filter::Delta(1).apply(&data);
        let raw_distinct = {
            let mut b = [false; 256];
            for &x in &data {
                b[x as usize] = true;
            }
            b.iter().filter(|x| **x).count()
        };
        let d_distinct = {
            let mut b = [false; 256];
            for &x in &t {
                b[x as usize] = true;
            }
            b.iter().filter(|x| **x).count()
        };
        assert!(d_distinct < raw_distinct, "delta should concentrate the alphabet: {raw_distinct} -> {d_distinct}");
    }

    #[test]
    fn filter_header_round_trips() {
        for f in [Filter::None, Filter::Delta(1), Filter::Delta(4), Filter::Delta(12), Filter::Delta(1 << 20), Filter::Numbers(8)] {
            let mut buf = Vec::new();
            write_filter_header(f, &mut buf);
            let (back, rest) = read_filter_header(&buf).unwrap();
            assert_eq!(back, f);
            assert!(rest.is_empty());
        }
    }

    #[test]
    fn filter_header_rejects_garbage() {
        assert!(read_filter_header(&[]).is_err());
        assert!(read_filter_header(&[9]).is_err());
        assert!(read_filter_header(&[1]).is_err()); // truncated varint
        assert!(read_filter_header(&[1, 0x80]).is_err());
        assert!(read_filter_header(&[1, 0]).is_err()); // distance 0
        assert!(read_filter_header(&[2]).is_err()); // truncated width varint
        assert!(read_filter_header(&[2, 0]).is_err()); // width 0
    }

    #[test]
    fn flags_encode_distance_one_distinctly() {
        use crate::format::flag;
        assert_eq!(Filter::Delta(1).flag_bits(), flag::FILTER_DELTA);
        assert_eq!(Filter::Delta(4).flag_bits(), flag::FILTER_DELTA | flag::FILTER_DELTA_N);
        assert_eq!(Filter::None.flag_bits(), 0);
        assert_eq!(Filter::Numbers(8).flag_bits(), flag::FILTER_NUMBERS);
    }

    #[test]
    fn numbers_round_trips_line_numbered_text() {
        let mut data = Vec::new();
        for i in 1..500 {
            data.extend_from_slice(format!("line {i}: the quick brown fox\n").as_bytes());
        }
        for w in [2u32, 5, 8, 32] {
            let f = Filter::Numbers(w);
            let t = f.apply(&data);
            assert_eq!(f.undo(&t).unwrap(), data, "width {w} did not round trip");
        }
    }

    #[test]
    fn numbers_round_trips_adversarial_bytes() {
        // Marker bytes, runs above the width, empty input, no digits at all.
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            b"no digits here!".to_vec(),
            vec![0xFF; 64],
            b"\xFF12 \xFF\x00345678901234567890 abc\xFF".to_vec(),
            {
                let mut v = b"a".to_vec();
                v.extend(vec![b'7'; 100]);
                v.push(b'b');
                v
            },
        ];
        for data in &cases {
            for w in [1u32, 8, 32] {
                let f = Filter::Numbers(w);
                assert_eq!(f.undo(&f.apply(data)).unwrap(), *data, "width {w}");
            }
        }
    }

    #[test]
    fn numbers_undo_rejects_corrupt_markers() {
        let f = Filter::Numbers(8);
        // Truncated marker / field.
        assert!(f.undo(&[0xFF]).is_err());
        assert!(f.undo(&[0xFF, b' ']).is_err()); // 1 byte, need 8
        // Field that is not spaces-then-digits.
        let mut bad = vec![0xFF];
        bad.extend_from_slice(b"12ab5678");
        assert!(f.undo(&bad).is_err());
        // All-spaces field (encoder never emits a zero-length run).
        let mut spaces = vec![0xFF];
        spaces.extend_from_slice(b"        ");
        assert!(f.undo(&spaces).is_err());
        // Escape decodes to a literal marker.
        assert_eq!(f.undo(&[0xFF, 0x00]).unwrap(), vec![0xFF]);
        // Width 0 is rejected, not silently accepted.
        assert!(Filter::Numbers(0).undo(b"abc").is_err());
    }

    #[test]
    fn numbers_aligns_variable_width_runs() {
        // The whole point: runs of different lengths land at one fixed stride.
        let data = b"a1b22c333d";
        let t = Filter::Numbers(4).apply(data);
        // "1" -> FF + 3sp + "1"; "22" -> FF + 2sp + "22"; "333" -> FF + 1sp + "333".
        assert_eq!(&t, b"a\xFF   1b\xFF  22c\xFF 333d");
        assert_eq!(Filter::Numbers(4).undo(&t).unwrap(), data);
    }

    #[test]
    fn best_delta_prefers_a_shallow_distance_for_pcm() {
        // Fake 16-bit PCM: little-endian, slow ramp => delta distance 2.
        let mut pcm = Vec::new();
        let mut v: i16 = 0;
        for _ in 0..4000 {
            pcm.extend_from_slice(&v.to_le_bytes());
            v = v.wrapping_add(3);
        }
        let d = best_delta_distance(&pcm, &[1, 2, 4, 8, 16]);
        assert!(d == 1 || d == 2, "expected a shallow delta for smooth PCM, got {d}");
    }

    #[test]
    fn best_delta_handles_empty_candidates() {
        assert_eq!(best_delta_distance(b"abc", &[]), 0);
    }
}
