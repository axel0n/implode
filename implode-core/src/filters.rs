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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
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
    /// Pad digit runs then matrix-transpose fixed-stride lines (C4 build).
    ///
    /// Padding (same as [`Filter::Numbers`]) equalizes line lengths AND puts
    /// markers at fixed columns; transposing the padded `stride`-byte rows
    /// turns slow-varying digit columns (counters) into long constant runs
    /// and scatters static text into constant columns. `width` is the digit
    /// pad width, `stride` the padded line length in bytes (including `\n`),
    /// `head` the leading bytes before the first full row (mid-line chunk
    /// starts; padded like everything else and rejoined before unpadding, so
    /// fields never straddle the split); the ragged tail is derivable as
    /// `(len - head) % stride` and needs no storage.
    ///
    /// `padded` is the numbers-padded input the gate already materialized to
    /// decide the layout: `apply` reuses it instead of padding twice (the
    /// dominant filter cost on large chunks). Shared (`Arc`) so the few
    /// `Filter` moves stay pointer-sized; never serialized (the header
    /// carries width/stride/head only) and never consulted on decode (the
    /// decoder rebuilds from columns). Empty on filters read back from disk.
    Transpose {
        width: u32,
        stride: u32,
        head: u32,
        padded: std::sync::Arc<Vec<u8>>,
    },
    /// Split even and odd byte positions into two contiguous planes:
    /// `out = data[0::2] ++ data[1::2]`. UTF-16 text stores one zero-byte
    /// plane next to the character plane, so this turns every code unit's
    /// high byte into a long zero run and lets the normal LZ path match the
    /// text as 8-bit data. Universal and reversible for any length (the
    /// even plane owns the extra byte when the input length is odd), so the
    /// gate only has to decide whether it pays; it is not lossy.
    EvenOdd,
    /// Transpose a rectangular CSV chunk from row-major to column-major.
    ///
    /// Every complete row is split on `,`; the fields are emitted column by
    /// column (fields inside a column separated by `,`, columns separated by
    /// `0x00`). Commas and the row newlines are replaced exactly, so the
    /// transform is length-preserving. The leading partial row (`head`) and the
    /// trailing partial row (`tail`) are copied verbatim: chunk boundaries are
    /// not row boundaries. `rows`/`cols` are the complete rows/fields the
    /// encoder saw; `head`/`tail` are byte lengths. Quoted fields (embedded
    /// commas) and NUL bytes are rejected by the gate.
    CsvTranspose {
        head: u32,
        rows: u32,
        cols: u32,
        tail: u32,
    },
    /// x86 branch conversion (BCJ): turn the 32-bit relative operand of every
    /// `E8`/`E9` (call/jmp) into an offset from the start of this chunk.
    ///
    /// Relative call targets vary with the call site, so the same function
    /// reached from two places has two different byte patterns. Adding the
    /// instruction position makes both patterns the same chunk-relative
    /// address, which the matcher can then repeat. The transform is its own
    /// inverse with a subtract, and only the four operand bytes change; the
    /// scanner skips those bytes, so encode and decode visit identical
    /// positions. No parameters: the chunk start is the origin.
    X86Bcj,
    /// Transpose the first `width` bytes of every complete line.
    ///
    /// Logs and other line-oriented records repeat a fixed-width prefix (a
    /// timestamp, pid/tid, level) while the message varies. Row-major, the
    /// prefix sits at a different offset in every line, so LZ sees only the
    /// short repeats inside each prefix. Taking the prefix column-major turns
    /// each prefix byte into a long, slowly varying run and leaves the message
    /// line-major, where it still matches normally.
    ///
    /// `width == 0` is the gate's "try several widths" marker; the trial
    /// replaces it with a concrete width before anything is written. Lines
    /// shorter than `width` are marked in `mask` and copied whole into the
    /// message section, so blank/short lines do not disable the filter.
    /// `head`/`tail` are the partial first/last lines at a chunk boundary.
    PrefixTranspose {
        width: u32,
        rows: u32,
        head: u32,
        tail: u32,
        mask: Vec<u8>,
    },
    /// Strip leading spaces from every complete line, storing the indent counts.
    ///
    /// Code and other line-oriented records repeat indentation while the message
    /// varies. Taking the leading spaces out of the message turns every line into
    /// a message that starts at column 0, which the LZ path can match across
    /// lines. The indent counts ride in the header; the decoder re-adds them.
    ///
    /// `rows`/`head`/`tail` are the complete lines and the partial first/last
    /// lines at a chunk boundary. `mask` holds one indent count per complete
    /// line (0..=255 spaces; lines with more are rejected by the gate).
    IndentStrip {
        rows: u32,
        head: u32,
        tail: u32,
        mask: Vec<u8>,
    },
    /// Fixed-record column transpose: each record is exactly N bytes, transpose
    /// column-major (tag 9). The first `head` bytes are copied verbatim; then
    /// `rows` records of exactly `record_size` bytes are transposed (column j
    /// gets bytes j, j+record_size, j+2*record_size...); the final `tail` bytes
    /// are copied verbatim. Length-preserving with no delimiters.
    RecordTranspose {
        head: u32,
        rows: u32,
        record_size: u32,
        tail: u32,
    },
    /// UTF-16 plane split followed by `inner` (tag 10).
    ///
    /// The split is a *normalisation*, not a competitor: on UTF-16 every
    /// character alternates with a zero byte, so line/CSV/prefix transforms
    /// cannot see the text at all. Splitting the planes first turns the chunk
    /// into ordinary 8-bit text plus a zero run, and the inner filter then
    /// composes with it. Measured on the T1 syslog slices: apache 173,587 ->
    /// 141,722, mac 175,377 -> 152,752, linux 120,951 -> 109,221.
    Deint(Box<Filter>),
    /// Move the first `width` bytes of every complete line into one block and
    /// keep the remainders contiguous (tag 11). See [`apply_prefix_split`].
    PrefixSplit {
        width: u32,
        rows: u32,
        head: u32,
        tail: u32,
        mask: Vec<u8>,
    },
    /// Replace common whole words with a two-byte token from a fixed dictionary
    /// (tag 12). `0x00 code` is a token; `0x00 0xFF` is a literal NUL. The
    /// transform is lossless and trial-gated; it only runs on wordy ASCII.
    WordToken,
    /// Per-chunk trained word dictionary (tag 13). Same token format as
    /// [`Filter::WordToken`], but the selected words ride in the filter header so
    /// they can match the actual file's vocabulary.
    WordDict(std::sync::Arc<Vec<Vec<u8>>>),
    /// Range-checked x86/x64 address conversion (tag 90). `flags` picks the
    /// operand kinds (see the `X86_*` constants); an operand is converted only
    /// when it sign-extends from `bits` bits, so data bytes that merely look
    /// like an opcode are mostly left alone. See [`x86_ex`].
    /// With [`X86_TABLE`], `tab_n` 12-byte function-table records start at
    /// `tab` (see [`find_func_table`]); the code scan skips them.
    X86Ex {
        flags: u8,
        bits: u8,
        tab: u32,
        tab_n: u32,
    },
    /// Row-to-row numeric delta per CSV column, then `inner` (tag 80). The
    /// bytes are the per-column delta order (0 off, 1 first, 2 second; columns
    /// past the end use 1). See [`apply_num_delta`].
    NumDelta(std::sync::Arc<Vec<u8>>, Box<Filter>),
    /// Log timestamp delta, then `inner` (tag 150). The first `dd:dd:dd[.,ddd]`
    /// field in each line's first 48 units has its digits replaced by the
    /// decimal difference from the previous line's field (mod 10^digits), so a
    /// steady clock becomes a run of small numbers. Only digits change, so the
    /// field is found at the same place on decode. `true` = UTF-16LE units.
    TsDelta(bool, Box<Filter>),
    /// Log template split (tag 151): per-line templates (digit-free tokens),
    /// template ids and per-slot value streams. See [`apply_log_template`].
    LogTemplate,
}

/// [`Filter::X86Ex`] flag: E8/E9 call/jmp rel32.
pub const X86_CALL: u8 = 1;
/// [`Filter::X86Ex`] flag: x64 RIP-relative `[rip+disp32]` memory operands.
pub const X86_RIP: u8 = 2;
/// [`Filter::X86Ex`] flag: delta-code a sorted `.pdata`-style function table.
pub const X86_TABLE: u8 = 4;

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
            Filter::Transpose { .. } => 0,
            Filter::EvenOdd => 0,
            Filter::CsvTranspose { .. } => 0,
            Filter::X86Bcj => 0,
            Filter::PrefixTranspose { .. } => 0,
            Filter::IndentStrip { .. } => 0,
            Filter::RecordTranspose { .. } => 0,
            Filter::Deint(_) => 0,
            Filter::PrefixSplit { .. } => 0,
            Filter::WordToken => 0,
            Filter::WordDict(_) => 0,
            Filter::X86Ex { .. } => 0,
            Filter::NumDelta(..) => 0,
            Filter::TsDelta(..) => 0,
            Filter::LogTemplate => 0,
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
            // No free container flag bit remains (all 8 are assigned), so the
            // transpose filter sets none: the chunk filter tag + chunk-version
            // gate (v6+) carry the signal, and old binaries reject the chunk
            // version first — same rationale as the FILTER_NUMBERS comment.
            Filter::Transpose { .. } => 0,
            // Tag 4; old decoders reject the unknown tag loudly.
            Filter::EvenOdd => 0,
            // Tag 5; same unknown-tag rejection story.
            Filter::CsvTranspose { .. } => 0,
            // Tag 6; same.
            Filter::X86Bcj => 0,
            // Tag 7; same.
            Filter::PrefixTranspose { .. } => 0,
            // Tag 8; same.
            Filter::IndentStrip { .. } => 0,
            // Tag 9; same.
            Filter::RecordTranspose { .. } => 0,
            // Tag 10; same.
            Filter::Deint(_) => 0,
            // Tag 11; same.
            Filter::PrefixSplit { .. } => 0,
            // Tag 12; same.
            Filter::WordToken => 0,
            // Tag 13; same.
            Filter::WordDict(_) => 0,
            // Tag 90; same.
            Filter::X86Ex { .. } => 0,
            // Tag 80; same.
            Filter::NumDelta(..) => 0,
            Filter::TsDelta(..) => 0,
            Filter::LogTemplate => 0,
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
            Some(Filter::Delta(if flags & flag::FILTER_DELTA_N != 0 {
                0
            } else {
                1
            }))
        }
    }

    /// Apply the filter.
    ///
    /// The contract is `undo(apply(x)) == x` for every input `x` and every distance.
    pub fn apply(&self, data: &[u8]) -> Vec<u8> {
        match self {
            Filter::None => data.to_vec(),
            Filter::Delta(d) => apply_delta(data, *d as usize),
            Filter::Numbers(w) => apply_numbers(data, *w as usize),
            Filter::Transpose {
                width,
                stride,
                head,
                padded,
            } => {
                let cached = if padded.is_empty() {
                    None
                } else {
                    Some(&padded[..])
                };
                apply_transpose(
                    data,
                    *width as usize,
                    *stride as usize,
                    *head as usize,
                    cached,
                )
            }
            Filter::EvenOdd => apply_even_odd(data),
            Filter::CsvTranspose { .. } => apply_csv_transpose(data),
            Filter::RecordTranspose {
                rows,
                record_size,
                head,
                tail,
            } => apply_record_transpose(
                data,
                *head as usize,
                *rows as usize,
                *record_size as usize,
                *tail as usize,
            ),
            Filter::X86Bcj => apply_x86_bcj(data),
            Filter::PrefixTranspose { width, .. } => apply_prefix_transpose(data, *width as usize),
            Filter::IndentStrip {
                rows,
                head,
                tail,
                mask,
            } => apply_indent_strip(data, *rows as usize, *head as usize, *tail as usize, mask),
            Filter::Deint(inner) => inner.apply(&apply_even_odd(data)),
            Filter::PrefixSplit { width, .. } => apply_prefix_split(data, *width as usize),
            Filter::WordToken => apply_word_token(data),
            Filter::WordDict(words) => apply_word_dict(data, words),
            Filter::X86Ex {
                flags,
                bits,
                tab,
                tab_n,
            } => x86_ex(data, *flags, *bits, *tab as usize, *tab_n as usize, true),
            Filter::NumDelta(modes, inner) => inner.apply(&apply_num_delta(data, modes)),
            Filter::TsDelta(wide, inner) => inner.apply(&apply_ts_delta(data, *wide, true)),
            Filter::LogTemplate => apply_log_template(data),
        }
    }

    /// Invert the filter. The exact inverse of [`Filter::apply`].
    ///
    /// Fallible because decode input is untrusted: a corrupt marker structure
    /// (numbers/transpose filter) must be an error, never silent garbage. Delta undo is
    /// total (wrapping arithmetic) and only fails on programmer error.
    pub fn undo(&self, data: &[u8]) -> crate::Result<Vec<u8>> {
        match self {
            Filter::None => Ok(data.to_vec()),
            Filter::Delta(d) => Ok(undo_delta(data, *d as usize)),
            Filter::Numbers(w) => undo_numbers(data, *w as usize),
            Filter::Transpose {
                width,
                stride,
                head,
                ..
            } => undo_transpose(data, *width as usize, *stride as usize, *head as usize),
            Filter::EvenOdd => Ok(undo_even_odd(data)),
            Filter::CsvTranspose {
                head,
                rows,
                cols,
                tail,
            } => undo_csv_transpose(
                data,
                *head as usize,
                *rows as usize,
                *cols as usize,
                *tail as usize,
            ),
            Filter::RecordTranspose {
                head,
                rows,
                record_size,
                tail,
            } => undo_record_transpose(
                data,
                *head as usize,
                *rows as usize,
                *record_size as usize,
                *tail as usize,
            ),
            Filter::X86Bcj => Ok(undo_x86_bcj(data)),
            Filter::PrefixTranspose {
                width,
                rows,
                head,
                tail,
                mask,
            } => undo_prefix_transpose(
                data,
                *width as usize,
                *rows as usize,
                *head as usize,
                *tail as usize,
                mask,
            ),
            Filter::IndentStrip {
                rows,
                head,
                tail,
                mask,
            } => undo_indent_strip(data, *rows as usize, *head as usize, *tail as usize, mask),
            Filter::Deint(inner) => Ok(undo_even_odd(&inner.undo(data)?)),
            Filter::PrefixSplit {
                width,
                rows,
                head,
                tail,
                mask,
            } => undo_prefix_split(
                data,
                *width as usize,
                *rows as usize,
                *head as usize,
                *tail as usize,
                mask,
            ),
            Filter::WordToken => undo_word_token(data),
            Filter::WordDict(words) => undo_word_dict(data, words),
            Filter::X86Ex {
                flags,
                bits,
                tab,
                tab_n,
            } => {
                if *flags & X86_TABLE != 0 && *tab as usize + 12 * *tab_n as usize > data.len() {
                    return Err(crate::format_err("x86 function table outside chunk"));
                }
                Ok(x86_ex(
                    data,
                    *flags,
                    *bits,
                    *tab as usize,
                    *tab_n as usize,
                    false,
                ))
            }
            Filter::NumDelta(modes, inner) => match **inner {
                Filter::CsvTranspose {
                    head,
                    rows,
                    cols,
                    tail,
                } => undo_num_delta_csv(
                    data,
                    head as usize,
                    rows as usize,
                    cols as usize,
                    tail as usize,
                    modes,
                ),
                _ => undo_num_delta(&inner.undo(data)?, modes),
            },
            Filter::TsDelta(wide, inner) => Ok(apply_ts_delta(&inner.undo(data)?, *wide, false)),
            Filter::LogTemplate => undo_log_template(data),
        }
    }
}

/// Serialise the filter's own parameters (currently just the delta distance) as a varint.
pub fn write_filter_header(f: &Filter, out: &mut Vec<u8>) {
    match f {
        Filter::None => out.push(0),
        Filter::Delta(d) => {
            out.push(1);
            put_u32_varint(out, *d);
        }
        Filter::Numbers(w) => {
            out.push(2);
            put_u32_varint(out, *w);
        }
        Filter::Transpose {
            width,
            stride,
            head,
            ..
        } => {
            out.push(3);
            put_u32_varint(out, *width);
            put_u32_varint(out, *stride);
            // Head length rides the header so mid-line chunk starts stay
            // exact (see apply_transpose); the ragged tail is derivable as
            // (len - head) % stride and needs no storage. The padded cache
            // never serializes (matched by `..` above).
            put_u32_varint(out, *head);
        }
        Filter::EvenOdd => out.push(4),
        Filter::CsvTranspose {
            head,
            rows,
            cols,
            tail,
        } => {
            out.push(5);
            put_u32_varint(out, *head);
            put_u32_varint(out, *rows);
            put_u32_varint(out, *cols);
            put_u32_varint(out, *tail);
        }
        Filter::X86Bcj => out.push(6),
        Filter::PrefixTranspose {
            width,
            rows,
            head,
            tail,
            mask,
        } => {
            out.push(7);
            put_u32_varint(out, *width);
            put_u32_varint(out, *rows);
            put_u32_varint(out, *head);
            put_u32_varint(out, *tail);
            put_u32_varint(out, mask.len() as u32);
            out.extend_from_slice(mask);
        }
        Filter::IndentStrip {
            rows,
            head,
            tail,
            mask,
        } => {
            out.push(8);
            put_u32_varint(out, *rows);
            put_u32_varint(out, *head);
            put_u32_varint(out, *tail);
            put_u32_varint(out, mask.len() as u32);
            out.extend_from_slice(mask);
        }
        Filter::RecordTranspose {
            head,
            rows,
            record_size,
            tail,
        } => {
            out.push(9);
            put_u32_varint(out, *head);
            put_u32_varint(out, *rows);
            put_u32_varint(out, *record_size);
            put_u32_varint(out, *tail);
        }
        // `Deint(None)` is exactly EvenOdd, and the reader rejects an empty Deint.
        Filter::Deint(inner) if inner.is_none() => out.push(4),
        Filter::Deint(inner) => {
            out.push(10);
            write_filter_header(inner, out);
        }
        Filter::PrefixSplit {
            width,
            rows,
            head,
            tail,
            mask,
        } => {
            out.push(11);
            put_u32_varint(out, *width);
            put_u32_varint(out, *rows);
            put_u32_varint(out, *head);
            put_u32_varint(out, *tail);
            put_u32_varint(out, mask.len() as u32);
            out.extend_from_slice(mask);
        }
        Filter::WordToken => out.push(12),
        Filter::WordDict(words) => {
            out.push(13);
            put_u32_varint(out, words.len() as u32);
            for w in words.iter() {
                put_u32_varint(out, w.len() as u32);
                out.extend_from_slice(w);
            }
        }
        Filter::X86Ex {
            flags,
            bits,
            tab,
            tab_n,
        } => {
            out.push(90);
            out.push(*flags);
            out.push(*bits);
            if flags & X86_TABLE != 0 {
                put_u32_varint(out, *tab);
                put_u32_varint(out, *tab_n);
            }
        }
        Filter::NumDelta(modes, inner) => {
            out.push(80);
            put_u32_varint(out, modes.len() as u32);
            out.extend_from_slice(modes);
            write_filter_header(inner, out);
        }
        Filter::TsDelta(wide, inner) => {
            out.push(150);
            out.push(u8::from(*wide));
            write_filter_header(inner, out);
        }
        Filter::LogTemplate => out.push(151),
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
    read_filter_header_at(b, 0)
}

/// Depth-bounded worker for [`read_filter_header`]: a hostile chunk must not be
/// able to nest wrappers until the decoder's stack overflows.
fn read_filter_header_at(b: &[u8], depth: u32) -> crate::Result<(Filter, &[u8])> {
    if b.is_empty() {
        return Err(crate::format_err("chunk is missing its filter header"));
    }
    if depth > 4 {
        return Err(crate::format_err("filter nesting too deep"));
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
        3 => {
            let mut i = 1usize;
            let w = get_u32_varint(b, &mut i, "transpose width")?;
            let s = get_u32_varint(b, &mut i, "transpose stride")?;
            let h = get_u32_varint(b, &mut i, "transpose head")?;
            if w == 0 || w > 255 {
                return Err(crate::format_err("transpose width out of range"));
            }
            if s < 2 || s > MAX_TRANSPOSE_STRIDE as u32 {
                return Err(crate::format_err("transpose stride out of range"));
            }
            if h >= s {
                return Err(crate::format_err("transpose head not inside first row"));
            }
            // Decoded filters carry no padded cache (decode rebuilds from
            // columns); the empty Arc routes apply() to recompute.
            let empty: std::sync::Arc<Vec<u8>> = std::sync::Arc::new(Vec::new());
            Ok((
                Filter::Transpose {
                    width: w,
                    stride: s,
                    head: h,
                    padded: empty,
                },
                &b[i..],
            ))
        }
        4 => Ok((Filter::EvenOdd, &b[1..])),
        5 => {
            let mut i = 1usize;
            let head = get_u32_varint(b, &mut i, "csv head")?;
            let rows = get_u32_varint(b, &mut i, "csv rows")?;
            let cols = get_u32_varint(b, &mut i, "csv cols")?;
            let tail = get_u32_varint(b, &mut i, "csv tail")?;
            if rows < 2 || !(2..=512).contains(&cols) {
                return Err(crate::format_err("csv layout out of range"));
            }
            Ok((
                Filter::CsvTranspose {
                    head,
                    rows,
                    cols,
                    tail,
                },
                &b[i..],
            ))
        }
        6 => Ok((Filter::X86Bcj, &b[1..])),
        7 => {
            let mut i = 1usize;
            let width = get_u32_varint(b, &mut i, "prefix width")?;
            let rows = get_u32_varint(b, &mut i, "prefix rows")?;
            let head = get_u32_varint(b, &mut i, "prefix head")?;
            let tail = get_u32_varint(b, &mut i, "prefix tail")?;
            let mask_len = get_u32_varint(b, &mut i, "prefix mask")? as usize;
            if width == 0 || width > 4096 || rows < 2 {
                return Err(crate::format_err("prefix layout out of range"));
            }
            let want = (rows as usize).div_ceil(8);
            if mask_len != 0 && mask_len != want {
                return Err(crate::format_err("prefix mask length mismatch"));
            }
            if i + mask_len > b.len() {
                return Err(crate::format_err("truncated prefix mask"));
            }
            let mask = b[i..i + mask_len].to_vec();
            i += mask_len;
            Ok((
                Filter::PrefixTranspose {
                    width,
                    rows,
                    head,
                    tail,
                    mask,
                },
                &b[i..],
            ))
        }
        8 => {
            let mut i = 1usize;
            let rows = get_u32_varint(b, &mut i, "indent rows")?;
            let head = get_u32_varint(b, &mut i, "indent head")?;
            let tail = get_u32_varint(b, &mut i, "indent tail")?;
            let mask_len = get_u32_varint(b, &mut i, "indent mask")? as usize;
            if rows < 2 || head as usize > b.len() || tail as usize > b.len() - head as usize {
                return Err(crate::format_err("indent layout outside chunk"));
            }
            if mask_len != rows as usize {
                return Err(crate::format_err("indent mask length mismatch"));
            }
            if i + mask_len > b.len() {
                return Err(crate::format_err("truncated indent mask"));
            }
            let mask = b[i..i + mask_len].to_vec();
            i += mask_len;
            Ok((
                Filter::IndentStrip {
                    rows,
                    head,
                    tail,
                    mask,
                },
                &b[i..],
            ))
        }
        9 => {
            let mut i = 1usize;
            let head = get_u32_varint(b, &mut i, "record head")?;
            let rows = get_u32_varint(b, &mut i, "record rows")?;
            let record_size = get_u32_varint(b, &mut i, "record size")?;
            let tail = get_u32_varint(b, &mut i, "record tail")?;
            if rows < 2 || !(2..=65536).contains(&record_size) {
                return Err(crate::format_err("record layout out of range"));
            }
            Ok((
                Filter::RecordTranspose {
                    head,
                    rows,
                    record_size,
                    tail,
                },
                &b[i..],
            ))
        }
        10 => {
            let (inner, rest) = read_filter_header_at(&b[1..], depth + 1)?;
            if inner.is_none() {
                return Err(crate::format_err("deint filter needs an inner filter"));
            }
            Ok((Filter::Deint(Box::new(inner)), rest))
        }
        11 => {
            let mut i = 1usize;
            let width = get_u32_varint(b, &mut i, "prefix split width")?;
            let rows = get_u32_varint(b, &mut i, "prefix split rows")?;
            let head = get_u32_varint(b, &mut i, "prefix split head")?;
            let tail = get_u32_varint(b, &mut i, "prefix split tail")?;
            let mask_len = get_u32_varint(b, &mut i, "prefix split mask")? as usize;
            if width == 0 || width > 4096 || rows < 2 {
                return Err(crate::format_err("prefix split layout out of range"));
            }
            if mask_len > (rows as usize).div_ceil(8) {
                return Err(crate::format_err("prefix split mask too long"));
            }
            if i + mask_len > b.len() {
                return Err(crate::format_err("truncated prefix split mask"));
            }
            let mask = b[i..i + mask_len].to_vec();
            i += mask_len;
            // `head`/`tail` are validated against the decoded payload in
            // [`undo_prefix_split`]; the header reader only checks that the
            // numbers are sane.
            if head as usize > 1 << 30 || tail as usize > 1 << 30 {
                return Err(crate::format_err("prefix split layout out of range"));
            }
            Ok((
                Filter::PrefixSplit {
                    width,
                    rows,
                    head,
                    tail,
                    mask,
                },
                &b[i..],
            ))
        }
        12 => Ok((Filter::WordToken, &b[1..])),
        13 => {
            let mut i = 1usize;
            let n = get_u32_varint(b, &mut i, "word-dict count")? as usize;
            if n == 0 || n > 255 {
                return Err(crate::format_err("word-dict count out of range"));
            }
            let mut words = Vec::with_capacity(n);
            for _ in 0..n {
                let len = get_u32_varint(b, &mut i, "word-dict word length")? as usize;
                if len == 0 || len > 128 || i + len > b.len() {
                    return Err(crate::format_err("word-dict word out of range"));
                }
                let w = &b[i..i + len];
                if !w.iter().all(|&c| c.is_ascii_alphabetic()) {
                    return Err(crate::format_err("word-dict word is not alphabetic"));
                }
                words.push(w.to_vec());
                i += len;
            }
            Ok((Filter::WordDict(std::sync::Arc::new(words)), &b[i..]))
        }
        90 => {
            if b.len() < 3 || b[1] == 0 || !(8..=32).contains(&b[2]) {
                return Err(crate::format_err("x86 filter header out of range"));
            }
            let mut i = 3usize;
            let (mut tab, mut tab_n) = (0, 0);
            if b[1] & X86_TABLE != 0 {
                tab = get_u32_varint(b, &mut i, "x86 table start")?;
                tab_n = get_u32_varint(b, &mut i, "x86 table count")?;
                if tab_n == 0 || tab_n > 1 << 26 {
                    return Err(crate::format_err("x86 table count out of range"));
                }
            }
            Ok((
                Filter::X86Ex {
                    flags: b[1],
                    bits: b[2],
                    tab,
                    tab_n,
                },
                &b[i..],
            ))
        }
        80 => {
            let mut i = 1usize;
            let n = get_u32_varint(b, &mut i, "num-delta columns")? as usize;
            if n > 512 || i + n > b.len() || b[i..i + n].iter().any(|&m| m > 2) {
                return Err(crate::format_err("num-delta modes out of range"));
            }
            let modes = b[i..i + n].to_vec();
            let (inner, rest) = read_filter_header_at(&b[i + n..], depth + 1)?;
            Ok((
                Filter::NumDelta(std::sync::Arc::new(modes), Box::new(inner)),
                rest,
            ))
        }
        150 => {
            let wide = match b.get(1) {
                Some(0) => false,
                Some(1) => true,
                _ => return Err(crate::format_err("ts-delta flags out of range")),
            };
            let (inner, rest) = read_filter_header_at(&b[2..], depth + 1)?;
            Ok((Filter::TsDelta(wide, Box::new(inner)), rest))
        }
        151 => Ok((Filter::LogTemplate, &b[1..])),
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

/// Maximum transpose stride in bytes (idea: C4 transpose filter). Bounds the
/// header, the per-column working set, and the gate's uniformity scan.
pub const MAX_TRANSPOSE_STRIDE: usize = 4096;

/// Pad digit runs, then matrix-transpose the fixed-stride rows.
///
/// Layout: `[head][col_0]...[col_{stride-1}][tail]`, where the whole input is
/// padded first (including the head region) and `head` splits PADDED
/// coordinates on both sides; each column holds one byte per full row, and
/// `tail` is the ragged remainder. Padding everything (rather than skipping
/// the head) is what lets `apply` reuse the gate's full padded buffer instead
/// of padding twice; undo rejoins before unpadding, so marker fields can
/// never straddle the split. Totality: zero width, stride < 2, or empty input
/// are identity (the gate never emits them, but the transform must not panic
/// on anything).
fn apply_transpose(
    data: &[u8],
    width: usize,
    stride: usize,
    head: usize,
    cached: Option<&[u8]>,
) -> Vec<u8> {
    if width == 0 || stride < 2 || data.is_empty() {
        return data.to_vec();
    }
    // The gate already materialized the FULL padded stream to decide the
    // layout; reuse it instead of padding twice (the dominant cost of this
    // filter on large chunks). A missing cache (a filter read back from disk,
    // or unit tests calling apply directly) recomputes — same bytes either
    // way, since padding is a pure function of (data, width).
    let padded: Vec<u8>;
    let full: &[u8] = match cached {
        Some(p) if !p.is_empty() || data.is_empty() => p,
        _ => {
            padded = apply_numbers(data, width);
            &padded
        }
    };
    let head = head.min(full.len());
    let rest = &full[head..];
    let matrix_len = rest.len() - rest.len() % stride;
    let n_rows = matrix_len / stride;
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&full[..head]);
    for j in 0..stride {
        for k in 0..n_rows {
            out.push(rest[k * stride + j]);
        }
    }
    out.extend_from_slice(&rest[matrix_len..]);
    out
}

/// Inverse of [`apply_transpose`]: strict, returning an error on corrupt input.
///
/// Splits `[head][columns][tail]` using the header lengths (tail derived as
/// `(len - head) % stride`), rebuilds the rows, then runs the numbers undo
/// over the WHOLE rebuilt stream — head included, since apply pads the full
/// input. Rejoin-then-unpad keeps marker fields intact across the split, and
/// strict marker validation also guards the column structure. A corrupt file
/// errors; it never decodes to garbage.
fn undo_transpose(data: &[u8], width: usize, stride: usize, head: usize) -> crate::Result<Vec<u8>> {
    // Empty input is the fixed point of every degenerate apply (identity for
    // width 0, stride < 2, or empty data), so it decodes to itself regardless
    // of parameters — there is no structure to be corrupt in.
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if width == 0 {
        return Err(crate::format_err("transpose width must be >= 1"));
    }
    if !(2..=MAX_TRANSPOSE_STRIDE).contains(&stride) {
        return Err(crate::format_err("transpose stride out of range"));
    }
    if head >= stride {
        return Err(crate::format_err("transpose head not inside first row"));
    }
    if head > data.len() {
        return Err(crate::format_err("transpose head beyond input"));
    }
    let rest = &data[head..];
    let tail_len = rest.len() % stride;
    let matrix_len = rest.len() - tail_len;
    let n_rows = matrix_len / stride;
    let mut rebuilt = Vec::with_capacity(data.len());
    rebuilt.extend_from_slice(&data[..head]);
    for k in 0..n_rows {
        for j in 0..stride {
            rebuilt.push(rest[j * n_rows + k]);
        }
    }
    rebuilt.extend_from_slice(&rest[matrix_len..]);
    undo_numbers(&rebuilt, width)
}

/// Minimum full rows for the transpose gate: fewer rows barely move the
/// needle while still paying header + layout scan. Starting value; the bench
/// is the verdict.
pub const MIN_TRANSPOSE_ROWS: usize = 8;

/// Decide the transpose layout for already-padded data, if it is uniform.
///
/// Returns `(stride, head)` where `stride` is the common `\n`-terminated row
/// length and `head` the leading partial line (mid-line chunk starts; 0 when
/// the chunk starts at a line boundary). Head coordinates are PADDED
/// coordinates (apply pads the full input, so positions match on both
/// sides). Anchored on the first complete line: a single ragged opener is
/// absorbed as head, any other ragged line declines to `None` and the caller
/// falls back to plain numbers padding.
/// Uniformity is verified on the PADDED stream (padding equalizes digit-run
/// lengths, so raw raggedness from counters does not reach this check), and a
/// row count below [`MIN_TRANSPOSE_ROWS`] also declines.
pub fn transpose_layout(padded: &[u8]) -> Option<(u32, u32)> {
    // Newline positions. The layout is anchored on gap[1] — the first
    // COMPLETE line (it starts after a newline, so it cannot be a chunk-start
    // fragment): its length is the stride, and every later gap must match it.
    let mut nl: Vec<usize> = Vec::new();
    for (i, &b) in padded.iter().enumerate() {
        if b == b'\n' {
            nl.push(i);
        }
    }
    let n = nl.len();
    if n < 2 {
        return None;
    }
    let stride = nl[1] - nl[0];
    if !(2..=MAX_TRANSPOSE_STRIDE).contains(&stride) {
        return None;
    }
    // Head: bytes before the first complete row. Empty when the chunk starts
    // at a line boundary (first line has the stride length); a shorter prefix
    // is a mid-line chunk start and passes through. A longer one means the
    // opening is ragged, not uniform — decline to plain numbers padding.
    let first_len = nl[0] + 1;
    let head = if first_len == stride {
        0
    } else if first_len < stride {
        first_len
    } else {
        return None;
    };
    // Every later newline must land on the stride grid; the tail (after the
    // last newline, possibly empty) is free-form and derivable at decode.
    for j in 2..n {
        if nl[j] - nl[j - 1] != stride {
            return None;
        }
    }
    // Complete rows: the first line when head == 0, plus one per verified gap.
    let rows = (n - 1) + if head == 0 { 1 } else { 0 };
    if rows < MIN_TRANSPOSE_ROWS {
        return None;
    }
    Some((stride as u32, head as u32))
}

/// Decide a transpose filter for raw chunk data, if pad-then-transpose applies.
///
/// Pads digit runs to `width` (same as [`Filter::Numbers`]), then requires a
/// uniform line layout via [`transpose_layout`]. Returns the full variant
/// (width, stride, head, padded) or `None` to fall back to plain numbers
/// padding. The padded buffer rides along so `apply` never pads twice; the
/// numbers-density gate itself lives with the caller (it owns the sample
/// policy); this function assumes density already fired.
pub fn transpose_filter(data: &[u8], width: u32) -> Option<Filter> {
    if data.is_empty() {
        return None;
    }
    let padded = apply_numbers(data, width as usize);
    // A UTF-8 BOM makes the first physical line longer than every later line.
    // Treat it as the head instead of declining the whole chunk: this is the
    // common text-file layout, and leaving it out loses the transpose win.
    let prefix = if padded.starts_with(&[0xEF, 0xBB, 0xBF]) {
        3
    } else {
        0
    };
    let (stride, head) = transpose_layout(&padded[prefix..])?;
    let head = head + prefix as u32;
    if head >= stride {
        return None;
    }
    Some(Filter::Transpose {
        width,
        stride,
        head,
        padded: std::sync::Arc::new(padded),
    })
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

/// `out = data[0::2] ++ data[1::2]`. The even plane owns the extra byte when
/// the input length is odd.
fn apply_even_odd(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    out.extend(data.iter().step_by(2));
    out.extend(data.iter().skip(1).step_by(2));
    out
}

/// Exact inverse of [`apply_even_odd`]. Total for every input, including
/// truncated/corrupt payloads: the container checksum and length gate reject
/// a bad stream, and this transform has no structure to validate.
fn undo_even_odd(data: &[u8]) -> Vec<u8> {
    let n_even = data.len() - data.len() / 2;
    let (even, odd) = data.split_at(n_even);
    let mut out = Vec::with_capacity(data.len());
    for i in 0..odd.len() {
        out.push(even[i]);
        out.push(odd[i]);
    }
    if even.len() > odd.len() {
        out.push(even[even.len() - 1]);
    }
    out
}

/// Detect a UTF-16-like byte layout worth trying [`Filter::EvenOdd`] on.
///
/// True when the sample has a UTF-16 BOM, or when one byte plane is almost
/// entirely zero while the other is not — the signature of ASCII-range
/// UTF-16LE/BE. This is only a candidate: `trial_filter` encodes the sample
/// with and without the filter and keeps it only on a real ≥1% win, so a
/// false positive costs one 64 KiB trial, never bytes.
/// Units (bytes, or UTF-16LE code units when `wide`) of the first
/// `dd:dd:dd[.,ddd]` field in a line's first 48 units, as digit offsets.
fn ts_field(ch: impl Fn(usize) -> u8, p: usize, n: usize) -> Option<&'static [usize]> {
    let d = |i: usize| ch(p + i).is_ascii_digit();
    if p + 8 > n || !(d(0) && d(1) && ch(p + 2) == b':' && d(3) && d(4) && ch(p + 5) == b':') {
        return None;
    }
    if !(d(6) && d(7)) {
        return None;
    }
    if p + 12 <= n && matches!(ch(p + 8), b'.' | b',') && d(9) && d(10) && d(11) {
        Some(&[0, 1, 3, 4, 6, 7, 9, 10, 11])
    } else {
        Some(&[0, 1, 3, 4, 6, 7])
    }
}

/// Encode (`encode`) or decode [`Filter::TsDelta`]. Total: any input is valid,
/// because the field is located by character class and only digits change.
pub fn apply_ts_delta(data: &[u8], wide: bool, encode: bool) -> Vec<u8> {
    let u = 1 + usize::from(wide);
    let n = data.len() / u;
    let ch = |i: usize| {
        if wide && data[2 * i + 1] != 0 {
            0
        } else {
            data[u * i]
        }
    };
    let mut out = data.to_vec();
    let mut prev = 0u64;
    let mut s = 0usize;
    while s < n {
        let mut p = s;
        while p < n && p < s + 48 && ch(p) != b'\n' {
            if let Some(pos) = ts_field(ch, p, n) {
                let m = 10u64.pow(pos.len() as u32);
                let x = pos
                    .iter()
                    .fold(0u64, |a, &k| a * 10 + u64::from(ch(p + k) - b'0'));
                let y = if encode {
                    (x + m - prev % m) % m
                } else {
                    (x + prev % m) % m
                };
                prev = if encode { x } else { y };
                let mut t = y;
                for &k in pos.iter().rev() {
                    out[u * (p + k)] = b'0' + (t % 10) as u8;
                    t /= 10;
                }
                break;
            }
            p += 1;
        }
        while p < n && ch(p) != b'\n' {
            p += 1;
        }
        s = p + 1;
    }
    out
}

/// Fire [`Filter::TsDelta`] when most lines of a 64 KiB sample carry a clock
/// field; returns the unit width (`true` = UTF-16LE).
pub fn ts_delta_gate(data: &[u8]) -> Option<bool> {
    let s = &data[..data.len().min(64 << 10)];
    let wide = even_odd_gate(s).is_some();
    let u = 1 + usize::from(wide);
    let n = s.len() / u;
    let ch = |i: usize| {
        if wide && s[2 * i + 1] != 0 {
            0
        } else {
            s[u * i]
        }
    };
    let (mut lines, mut hits, mut start) = (0usize, 0usize, 0usize);
    for i in 0..n {
        if ch(i) == b'\n' {
            lines += 1;
            hits += usize::from((start..i.min(start + 48)).any(|p| ts_field(ch, p, i).is_some()));
            start = i + 1;
        }
    }
    (lines >= 64 && hits * 2 >= lines).then_some(wide)
}

/// A log token is a template variable when it holds a digit.
fn tmpl_var(tok: &[u8]) -> bool {
    tok.iter().any(u8::is_ascii_digit)
}

/// [`Filter::LogTemplate`] encode. Lines are split on single spaces; tokens with a
/// digit become variable slots, the rest is the line's template. Output (all text):
/// `<templates>\n<lines>\n`, one template per line (`\x01` = slot, a literal token
/// starting with `\x01`/`\x02` gets a `\x02` prefix), one decimal template id per
/// line, then every (template, slot) stream in order, one value per line.
pub fn apply_log_template(data: &[u8]) -> Vec<u8> {
    let mut ids: std::collections::HashMap<Vec<u8>, u32> = std::collections::HashMap::new();
    let mut table: Vec<Vec<u8>> = Vec::new();
    let mut vars: Vec<Vec<Vec<u8>>> = Vec::new();
    let mut idtext = Vec::new();
    let mut lines = 0usize;
    let mut key = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        lines += 1;
        key.clear();
        for (i, tok) in line.split(|&b| b == b' ').enumerate() {
            if i > 0 {
                key.push(b' ');
            }
            if tmpl_var(tok) {
                key.push(1);
            } else {
                if matches!(tok.first(), Some(1 | 2)) {
                    key.push(2);
                }
                key.extend_from_slice(tok);
            }
        }
        let id = match ids.get(&key) {
            Some(&id) => id,
            None => {
                let id = table.len() as u32;
                ids.insert(key.clone(), id);
                let slots = line.split(|&b| b == b' ').filter(|t| tmpl_var(t)).count();
                table.push(key.clone());
                vars.push(vec![Vec::new(); slots]);
                id
            }
        };
        idtext.extend_from_slice(id.to_string().as_bytes());
        idtext.push(b'\n');
        let streams = &mut vars[id as usize];
        for (k, tok) in line
            .split(|&b| b == b' ')
            .filter(|t| tmpl_var(t))
            .enumerate()
        {
            streams[k].extend_from_slice(tok);
            streams[k].push(b'\n');
        }
    }
    let mut out = format!("{}\n{lines}\n", table.len()).into_bytes();
    for t in &table {
        out.extend_from_slice(t);
        out.push(b'\n');
    }
    out.extend_from_slice(&idtext);
    for s in vars.iter().flatten() {
        out.extend_from_slice(s);
    }
    out
}

/// Inverse of [`apply_log_template`]; Err on any malformed or trailing input.
pub fn undo_log_template(data: &[u8]) -> crate::Result<Vec<u8>> {
    let bad = || crate::format_err("log template stream is corrupt");
    let mut rest = data;
    let mut next = || -> crate::Result<&[u8]> {
        let i = rest.iter().position(|&b| b == b'\n').ok_or_else(bad)?;
        let (l, r) = (&rest[..i], &rest[i + 1..]);
        rest = r;
        Ok(l)
    };
    let num = |l: &[u8]| -> crate::Result<usize> {
        if l.is_empty() || l.len() > 10 || !l.iter().all(u8::is_ascii_digit) {
            return Err(bad());
        }
        std::str::from_utf8(l)
            .map_err(|_| bad())?
            .parse()
            .map_err(|_| bad())
    };
    let nt = num(next()?)?;
    let nl = num(next()?)?;
    if nt > data.len() || nl > data.len() || nl == 0 {
        return Err(bad());
    }
    let mut table = Vec::with_capacity(nt);
    for _ in 0..nt {
        table.push(next()?);
    }
    let mut line_ids = Vec::with_capacity(nl);
    let mut uses = vec![0usize; nt];
    for _ in 0..nl {
        let id = num(next()?)?;
        *uses.get_mut(id).ok_or_else(bad)? += 1;
        line_ids.push(id);
    }
    // Per template: its slot streams, each the values in line order.
    let mut streams: Vec<Vec<std::vec::IntoIter<&[u8]>>> = Vec::with_capacity(nt);
    for (t, &n) in table.iter().zip(&uses) {
        let slots = t.split(|&b| b == b' ').filter(|k| *k == [1]).count();
        let mut v = Vec::with_capacity(slots);
        for _ in 0..slots {
            let mut s = Vec::with_capacity(n);
            for _ in 0..n {
                s.push(next()?);
            }
            v.push(s.into_iter());
        }
        streams.push(v);
    }
    if !rest.is_empty() {
        return Err(bad());
    }
    let mut out = Vec::with_capacity(data.len());
    for (i, &id) in line_ids.iter().enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        let mut slot = 0usize;
        for (j, tok) in table[id].split(|&b| b == b' ').enumerate() {
            if j > 0 {
                out.push(b' ');
            }
            if tok == [1] {
                out.extend_from_slice(streams[id][slot].next().ok_or_else(bad)?);
                slot += 1;
            } else {
                out.extend_from_slice(tok.strip_prefix(&[2]).unwrap_or(tok));
            }
        }
    }
    Ok(out)
}

/// Offer [`Filter::LogTemplate`] on line data whose 64 KiB sample has at least
/// 200 lines and at most two distinct templates per three lines.
pub fn log_template_gate(data: &[u8]) -> Option<Filter> {
    let s = &data[..data.len().min(64 << 10)];
    let mut seen = std::collections::HashSet::new();
    let mut lines = 0usize;
    for line in s.split(|&b| b == b'\n') {
        lines += 1;
        let key: Vec<&[u8]> = line
            .split(|&b| b == b' ')
            .map(|t| if tmpl_var(t) { &b""[..] } else { t })
            .collect();
        seen.insert(key);
    }
    (lines >= 200 && seen.len() * 3 <= lines * 2).then_some(Filter::LogTemplate)
}

pub fn even_odd_gate(data: &[u8]) -> Option<Filter> {
    const SAMPLE: usize = 64 << 10;
    let s = &data[..data.len().min(SAMPLE)];
    if s.len() < 2 {
        return None;
    }
    let bom = (s[0] == 0xFF && s[1] == 0xFE) || (s[0] == 0xFE && s[1] == 0xFF);
    let n = s.len() & !1;
    if n == 0 {
        return None;
    }
    let mut zeros = [0usize; 2];
    for i in (0..n).step_by(2) {
        if s[i] == 0 {
            zeros[0] += 1;
        }
        if s[i + 1] == 0 {
            zeros[1] += 1;
        }
    }
    let half = n / 2;
    let one_zero_plane = (zeros[0] * 100 >= half * 90 && zeros[1] * 100 <= half * 25)
        || (zeros[1] * 100 >= half * 90 && zeros[0] * 100 <= half * 25);
    if bom || one_zero_plane {
        Some(Filter::EvenOdd)
    } else {
        None
    }
}

/// Every comma-separated field is `"..."` with no quote or comma inside. The
/// split already guarantees no comma inside a field; this rejects escaped
/// quotes and mixed quoting.
fn simple_quoted_row(line: &[u8]) -> bool {
    for field in line.split(|&b| b == b',') {
        let field = field.strip_suffix(b"\r").unwrap_or(field);
        if field.len() < 2 || field[0] != b'"' || field[field.len() - 1] != b'"' {
            return false;
        }
        if field[1..field.len() - 1].contains(&b'"') {
            return false;
        }
    }
    true
}

/// Parse the CSV layout of a chunk: `(head, rows, cols, tail)`.
///
/// The first line is always `head` (a mid-line chunk start must not be split),
/// and the bytes after the last newline are `tail` (the next chunk owns the
/// rest of that row). Every line in between must be complete and have the same
/// field count. NUL bytes are rejected because NUL is the column separator.
/// Simple fully-quoted rows are accepted (see [`simple_quoted_row`]); quoted
/// fields containing commas cannot be split safely and are rejected.
fn csv_layout(data: &[u8]) -> Option<(usize, usize, usize, usize)> {
    let first_nl = data.iter().position(|&b| b == b'\n')?;
    let last_nl = data.iter().rposition(|&b| b == b'\n')?;
    if last_nl <= first_nl {
        return None;
    }
    let head = first_nl + 1;
    let tail = data.len() - (last_nl + 1);
    let region = &data[head..=last_nl];
    if region.contains(&0) {
        return None;
    }
    // Quoted CSVs are common (the UCI appliances file is entirely quoted). A
    // simple quoted field has no comma or escaped quote inside, so splitting on
    // commas still finds the true columns and the byte-preserving transpose is
    // valid. Mixed quoted/unquoted rows stay rejected.
    let quoted = region.contains(&b'"');
    let mut rows = 0usize;
    let mut cols = 0usize;
    let mut start = 0usize;
    for (i, &b) in region.iter().enumerate() {
        if b != b'\n' {
            continue;
        }
        let line = &region[start..i];
        let n = line.iter().filter(|&&c| c == b',').count() + 1;
        if quoted && !simple_quoted_row(line) {
            return None;
        }
        if rows == 0 {
            if !(2..=512).contains(&n) {
                return None;
            }
            cols = n;
        } else if n != cols {
            return None;
        }
        rows += 1;
        start = i + 1;
    }
    if rows < 2 {
        return None;
    }
    Some((head, rows, cols, tail))
}

/// Detect a rectangular CSV chunk worth trying [`Filter::CsvTranspose`] on.
/// Conservative: at least eight complete rows, two fields, no quotes/NUL. The
/// per-chunk trial still decides; this only supplies a candidate.
pub fn csv_transpose_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 || data.len() > u32::MAX as usize {
        return None;
    }
    let (head, rows, cols, tail) = csv_layout(data)?;
    if rows < 8 {
        return None;
    }
    Some(Filter::CsvTranspose {
        head: head as u32,
        rows: rows as u32,
        cols: cols as u32,
        tail: tail as u32,
    })
}

/// Row-major to column-major over the complete rows, `head`/`tail` verbatim.
/// Length-preserving: the commas between rows become the commas between
/// fields, and the row newlines become one NUL per column.
fn apply_csv_transpose(data: &[u8]) -> Vec<u8> {
    let (head, rows, cols, tail) = match csv_layout(data) {
        Some(v) => v,
        None => return data.to_vec(),
    };
    let last_nl = data.len() - tail - 1;
    let region = &data[head..=last_nl];
    let mut bufs: Vec<Vec<u8>> = (0..cols).map(|_| Vec::new()).collect();
    for (i, line) in region.split(|&b| b == b'\n').take(rows).enumerate() {
        let mut it = line.split(|&b| b == b',');
        for buf in bufs.iter_mut() {
            let field = it.next().unwrap_or(&[]);
            buf.extend_from_slice(field);
            if i + 1 < rows {
                buf.push(b',');
            }
        }
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..head]);
    for buf in bufs {
        out.extend_from_slice(&buf);
        out.push(0);
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    debug_assert_eq!(out.len(), data.len());
    out
}

/// Exact inverse of [`apply_csv_transpose`]. The layout comes from the chunk
/// filter header, so corrupt params are a format error rather than garbage.
fn undo_csv_transpose(
    data: &[u8],
    head: usize,
    rows: usize,
    cols: usize,
    tail: usize,
) -> crate::Result<Vec<u8>> {
    if rows == 0 || cols < 2 || head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("csv layout outside chunk"));
    }
    // `rows` comes from the chunk header and is otherwise unbounded. Every row needs
    // at least one byte in the decoded stream, so a larger claim cannot be valid and
    // must not drive the per-row allocation below.
    if rows > data.len().saturating_add(1) {
        return Err(crate::format_err("csv row count exceeds chunk size"));
    }
    let mid = &data[head..data.len() - tail];
    let parts: Vec<&[u8]> = mid.split(|&b| b == 0).collect();
    if parts.len() != cols + 1 || !parts[cols].is_empty() {
        return Err(crate::format_err("csv column count mismatch"));
    }
    // Row-major output straight from one cursor per column: no per-row buffers.
    let mismatch = || crate::format_err("csv row count mismatch");
    let mut cur = vec![0usize; cols];
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..head]);
    for i in 0..rows {
        let last = i + 1 == rows;
        for (j, (part, c)) in parts[..cols].iter().zip(cur.iter_mut()).enumerate() {
            let rest = part.get(*c..).ok_or_else(mismatch)?;
            // Exactly `rows` fields per column: a comma after every field but the last.
            let k = match (rest.iter().position(|&b| b == b','), last) {
                (Some(k), false) => k,
                (None, true) => rest.len(),
                _ => return Err(mismatch()),
            };
            if j > 0 {
                out.push(b',');
            }
            out.extend_from_slice(&rest[..k]);
            *c += k + 1;
        }
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    Ok(out)
}

/// Fixed-record column transpose: each record is exactly `record_size` bytes.
/// The first `head` bytes are copied verbatim; then `rows` records of exactly
/// `record_size` bytes are transposed column-major (column j gets bytes at
/// offsets j, j+record_size, j+2*record_size...); the final `tail` bytes are
/// copied verbatim. Length-preserving with no delimiters.
fn apply_record_transpose(
    data: &[u8],
    head: usize,
    rows: usize,
    record_size: usize,
    tail: usize,
) -> Vec<u8> {
    if rows == 0 || record_size < 2 || head > data.len() || tail > data.len() - head {
        return data.to_vec();
    }
    let mid = &data[head..data.len() - tail];
    if mid.len() != rows * record_size {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..head]);
    for j in 0..record_size {
        for i in 0..rows {
            out.push(mid[i * record_size + j]);
        }
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    debug_assert_eq!(out.len(), data.len());
    out
}

/// Exact inverse of [`apply_record_transpose`].
fn undo_record_transpose(
    data: &[u8],
    head: usize,
    rows: usize,
    record_size: usize,
    tail: usize,
) -> crate::Result<Vec<u8>> {
    if rows == 0 || record_size < 2 || head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("record layout outside chunk"));
    }
    let mid = &data[head..data.len() - tail];
    if mid.len() != rows * record_size {
        return Err(crate::format_err("record body length mismatch"));
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..head]);
    let mut record = vec![0u8; record_size];
    for i in 0..rows {
        for j in 0..record_size {
            record[j] = mid[j * rows + i];
        }
        out.extend_from_slice(&record);
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    Ok(out)
}

/// Split a chunk into the partial first line (`head`), complete lines, and the
/// partial last line (`tail`), and record which complete lines are at least
/// `width` bytes long.
///
/// Returns `None` when the chunk has fewer than two complete lines or when no
/// line can contribute a prefix (a width that fits nothing cannot help).
fn prefix_layout(data: &[u8], width: usize) -> Option<(usize, usize, usize, Vec<u8>, usize)> {
    if width == 0 || width > 4096 || data.len() > u32::MAX as usize {
        return None;
    }
    let first_nl = data.iter().position(|&b| b == b'\n')?;
    let last_nl = data.iter().rposition(|&b| b == b'\n')?;
    if last_nl <= first_nl {
        return None;
    }
    let head = first_nl + 1;
    let tail = data.len() - (last_nl + 1);
    let region = &data[head..=last_nl];
    let mut rows = 0usize;
    let mut long = 0usize;
    let mut start = 0usize;
    let mut mask: Vec<u8> = Vec::new();
    for (i, &b) in region.iter().enumerate() {
        if b != b'\n' {
            continue;
        }
        let line_len = i - start;
        if rows.is_multiple_of(8) {
            mask.push(0);
        }
        if line_len >= width {
            long += 1;
            *mask.last_mut().expect("mask byte") |= 1 << (rows % 8);
        }
        rows += 1;
        start = i + 1;
    }
    if rows < 2 || long == 0 {
        return None;
    }
    // All-long is the common case (logs); the decoder reads an empty mask as
    // "every complete line has a prefix" and the header loses nothing.
    if long == rows {
        mask.clear();
    }
    Some((head, rows, tail, mask, long))
}

/// Build a concrete [`Filter::PrefixTranspose`] for `data` at `width`, or
/// `None` when the layout cannot support it.
pub(crate) fn prefix_filter_for(data: &[u8], width: u32) -> Option<Filter> {
    let (head, rows, tail, mask, _) = prefix_layout(data, width as usize)?;
    Some(Filter::PrefixTranspose {
        width,
        rows: rows as u32,
        head: head as u32,
        tail: tail as u32,
        mask,
    })
}

/// Candidate gate for [`Filter::PrefixTranspose`]. The real width comes from a
/// small trial; this only rejects chunks that are not line-oriented enough to
/// bother with one.
pub fn prefix_transpose_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 || data.len() > u32::MAX as usize {
        return None;
    }
    if data.iter().filter(|&&b| b == b'\n').count() < 8 {
        return None;
    }
    Some(Filter::PrefixTranspose {
        width: 0,
        rows: 0,
        head: 0,
        tail: 0,
        mask: Vec::new(),
    })
}

/// Build a [`Filter::PrefixSplit`] descriptor for `data` at `width`.
pub(crate) fn prefix_split_filter_for(data: &[u8], width: u32) -> Option<Filter> {
    let (head, rows, tail, mask, _) = prefix_layout(data, width as usize)?;
    Some(Filter::PrefixSplit {
        width,
        rows: rows as u32,
        head: head as u32,
        tail: tail as u32,
        mask,
    })
}

/// Candidate gate for [`Filter::PrefixSplit`]: same "is this line-oriented"
/// test as the transpose, because the two share a layout.
pub fn prefix_split_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 || data.len() > u32::MAX as usize {
        return None;
    }
    if data.iter().filter(|&&b| b == b'\n').count() < 8 {
        return None;
    }
    Some(Filter::PrefixSplit {
        width: 0,
        rows: 0,
        head: 0,
        tail: 0,
        mask: Vec::new(),
    })
}

/// Transpose the first `width` bytes of every complete line; copy `head`, the
/// per-line remainders, and `tail` verbatim. Output is the input plus the mask
/// (one bit per complete line), so it is never smaller by construction; the
/// win comes from what the LZ stage does with the columns.
fn apply_prefix_transpose(data: &[u8], width: usize) -> Vec<u8> {
    let (head, rows, tail, mask, _) = match prefix_layout(data, width) {
        Some(v) => v,
        None => return data.to_vec(),
    };
    let last_nl = data.len() - tail - 1;
    let region = &data[head..=last_nl];
    let lines: Vec<&[u8]> = region.split(|&b| b == b'\n').take(rows).collect();
    let mut out = Vec::with_capacity(data.len() + mask.len());
    out.extend_from_slice(&data[..head]);
    out.extend_from_slice(&mask);
    for j in 0..width {
        for line in &lines {
            if line.len() >= width {
                out.push(line[j]);
            }
        }
    }
    for line in &lines {
        if line.len() >= width {
            out.extend_from_slice(&line[width..]);
        } else {
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    debug_assert_eq!(out.len(), data.len() + mask.len());
    out
}

/// Exact inverse of [`apply_prefix_transpose`]. The layout comes from the chunk
/// header; corrupt params are a format error, never silent garbage.
fn undo_prefix_transpose(
    data: &[u8],
    width: usize,
    rows: usize,
    head: usize,
    tail: usize,
    mask: &[u8],
) -> crate::Result<Vec<u8>> {
    if width == 0 || width > 4096 || rows < 2 || head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("prefix layout outside chunk"));
    }
    let want_mask = rows.div_ceil(8);
    if !mask.is_empty() && mask.len() != want_mask {
        return Err(crate::format_err("prefix mask length mismatch"));
    }
    let all_long = mask.is_empty();
    let mut long = 0usize;
    for i in 0..rows {
        if all_long || mask[i / 8] & (1 << (i % 8)) != 0 {
            long += 1;
        }
    }
    let col_start = head + mask.len();
    let col_bytes = width
        .checked_mul(long)
        .ok_or_else(|| crate::format_err("prefix column size overflow"))?;
    let col_end = col_start
        .checked_add(col_bytes)
        .ok_or_else(|| crate::format_err("prefix column end overflow"))?;
    if col_end > data.len() - tail {
        return Err(crate::format_err("prefix columns outside chunk"));
    }
    let cols = &data[col_start..col_end];
    let rem = &data[col_end..data.len() - tail];
    let mut lines: Vec<Vec<u8>> = (0..rows).map(|_| Vec::with_capacity(width)).collect();
    let mut ci = 0usize;
    for _ in 0..width {
        for (i, line) in lines.iter_mut().enumerate() {
            if all_long || mask[i / 8] & (1 << (i % 8)) != 0 {
                line.push(cols[ci]);
                ci += 1;
            }
        }
    }
    let parts: Vec<&[u8]> = rem.split(|&b| b == b'\n').collect();
    if parts.len() != rows + 1 || !parts[rows].is_empty() {
        return Err(crate::format_err("prefix remainder row count mismatch"));
    }
    let mut out = Vec::with_capacity(data.len() - mask.len());
    out.extend_from_slice(&data[..head]);
    for (line, part) in lines.iter_mut().zip(parts.iter()) {
        line.extend_from_slice(part);
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    Ok(out)
}

/// Split the first `width` bytes of every complete line into their own block,
/// leaving the remainders contiguous (tag 11).
///
/// This is the *plain* form of the prefix idea: the column-major transpose
/// (tag 7) interleaves one column of every line, which measures 10-20% worse
/// than simply moving the prefix block aside — on the T1 syslog slices,
/// apache 156,508 vs 141,722 and mac 158,162 vs 152,752. The split keeps whole
/// prefixes adjacent (near-identical timestamps) and lets the remainder block
/// start at column `width` on every line. Output is the input plus the mask.
fn apply_prefix_split(data: &[u8], width: usize) -> Vec<u8> {
    let (head, rows, tail, mask, _) = match prefix_layout(data, width) {
        Some(v) => v,
        None => return data.to_vec(),
    };
    let last_nl = data.len() - tail - 1;
    let region = &data[head..=last_nl];
    let lines: Vec<&[u8]> = region.split(|&b| b == b'\n').take(rows).collect();
    let mut out = Vec::with_capacity(data.len() + mask.len());
    out.extend_from_slice(&data[..head]);
    out.extend_from_slice(&mask);
    for line in &lines {
        if line.len() >= width {
            out.extend_from_slice(&line[..width]);
        }
    }
    for line in &lines {
        if line.len() >= width {
            out.extend_from_slice(&line[width..]);
        } else {
            out.extend_from_slice(line);
        }
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    debug_assert_eq!(out.len(), data.len() + mask.len());
    out
}

/// Fixed word dictionary for [`Filter::WordToken`]. Keep well below 255: index 255 is
/// reserved for the literal-NUL escape.
const WORD_TOKENS: &[&[u8]] = &[
    b"the",
    b"of",
    b"and",
    b"to",
    b"in",
    b"a",
    b"is",
    b"that",
    b"for",
    b"it",
    b"as",
    b"was",
    b"with",
    b"be",
    b"by",
    b"on",
    b"not",
    b"this",
    b"are",
    b"or",
    b"from",
    b"at",
    b"which",
    b"but",
    b"have",
    b"an",
    b"had",
    b"they",
    b"you",
    b"were",
    b"their",
    b"one",
    b"all",
    b"we",
    b"can",
    b"her",
    b"has",
    b"there",
    b"been",
    b"if",
    b"more",
    b"when",
    b"will",
    b"would",
    b"who",
    b"so",
    b"no",
    b"she",
    b"other",
    b"its",
    b"may",
    b"what",
    b"up",
    b"out",
    b"them",
    b"than",
    b"some",
    b"could",
    b"time",
    b"only",
    b"like",
    b"into",
    b"then",
    b"first",
    b"any",
    b"new",
    b"now",
    b"such",
    b"make",
    b"over",
    b"our",
    b"even",
    b"most",
    b"after",
    b"also",
    b"many",
    b"did",
    b"must",
    b"before",
    b"back",
    b"see",
    b"through",
    b"way",
    b"where",
    b"get",
    b"much",
    b"go",
    b"well",
    b"your",
    b"know",
    b"should",
    b"down",
    b"work",
    b"year",
    b"because",
    b"come",
    b"people",
    b"just",
    b"each",
    b"take",
    b"day",
    b"function",
    b"return",
    b"const",
    b"class",
    b"struct",
    b"impl",
    b"use",
    b"pub",
    b"let",
    b"else",
    b"while",
    b"match",
    b"self",
    b"true",
    b"false",
    b"null",
    b"import",
    b"export",
    b"default",
    b"async",
    b"await",
    b"string",
    b"value",
    b"data",
    b"file",
    b"line",
    b"text",
    b"test",
    b"code",
    b"error",
    b"result",
    b"type",
    b"name",
    b"path",
    b"user",
    b"index",
    b"size",
    b"list",
    b"item",
    b"does",
    b"here",
    b"these",
    b"those",
    b"being",
    b"under",
    b"about",
    b"same",
    b"very",
    b"still",
    b"both",
    b"between",
    b"each",
    b"world",
    b"life",
    b"part",
    b"place",
    b"case",
    b"point",
    b"form",
    b"The",
    b"And",
    b"In",
    b"To",
    b"Of",
    b"For",
    b"It",
    b"That",
    b"With",
    b"As",
    b"Was",
    b"On",
    b"At",
    b"From",
    b"This",
    b"But",
    b"Have",
    b"An",
    b"Had",
    b"They",
    b"You",
    b"Were",
    b"Their",
    b"One",
    b"All",
    b"We",
    b"Can",
    b"Her",
    b"Has",
    b"There",
    b"If",
    b"More",
    b"When",
    b"Will",
    b"Would",
    b"Who",
    b"He",
    b"She",
    b"Other",
    b"Its",
    b"May",
    b"What",
    b"Up",
    b"Out",
    b"Them",
    b"Than",
    b"Some",
    b"Could",
    b"Time",
    b"Only",
    b"Like",
    b"Into",
    b"Then",
    b"First",
    b"Any",
    b"New",
    b"Now",
    b"Such",
    b"Make",
    b"Over",
    b"Our",
    b"Even",
    b"Most",
    b"After",
    b"Also",
    b"Many",
    b"Did",
    b"Must",
    b"Before",
    b"Back",
    b"See",
    b"Through",
    b"Way",
    b"Where",
    b"Get",
    b"Much",
    b"Go",
    b"Well",
    b"Your",
    b"Know",
    b"Should",
    b"Down",
    b"Work",
    b"Year",
    b"Because",
    b"Come",
    b"People",
    b"Just",
    b"Take",
    b"Day",
];

fn word_map() -> &'static std::collections::HashMap<&'static [u8], u8> {
    use std::sync::OnceLock;
    static MAP: OnceLock<std::collections::HashMap<&'static [u8], u8>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut m = std::collections::HashMap::new();
        for (i, w) in WORD_TOKENS.iter().enumerate().take(255) {
            m.entry(*w).or_insert(i as u8);
        }
        m
    })
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphabetic()
}

fn apply_word_token(data: &[u8]) -> Vec<u8> {
    let map = word_map();
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == 0 {
            out.extend_from_slice(&[0, 0xFF]);
            i += 1;
            continue;
        }
        if is_word_byte(data[i]) {
            let mut j = i + 1;
            while j < data.len() && is_word_byte(data[j]) {
                j += 1;
            }
            if j - i >= 3 {
                if let Some(&code) = map.get(&data[i..j]) {
                    out.push(0);
                    out.push(code);
                    i = j;
                    continue;
                }
            }
            out.extend_from_slice(&data[i..j]);
            i = j;
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn undo_word_token(data: &[u8]) -> crate::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if b != 0 {
            out.push(b);
            i += 1;
            continue;
        }
        if i + 1 >= data.len() {
            return Err(crate::format_err("truncated word-token escape"));
        }
        let code = data[i + 1];
        if code == 0xFF {
            out.push(0);
        } else if let Some(w) = WORD_TOKENS.get(code as usize) {
            out.extend_from_slice(w);
        } else {
            return Err(crate::format_err("word-token index out of range"));
        }
        i += 2;
    }
    Ok(out)
}

fn apply_word_dict(data: &[u8], words: &[Vec<u8>]) -> Vec<u8> {
    use std::collections::HashMap;
    let mut map: HashMap<&[u8], u8> = HashMap::with_capacity(words.len());
    for (i, w) in words.iter().enumerate().take(255) {
        map.entry(w.as_slice()).or_insert(i as u8);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == 0 {
            out.extend_from_slice(&[0, 0xFF]);
            i += 1;
            continue;
        }
        if is_word_byte(data[i]) {
            let mut j = i + 1;
            while j < data.len() && is_word_byte(data[j]) {
                j += 1;
            }
            if j - i >= 3 {
                if let Some(&code) = map.get(&data[i..j]) {
                    out.push(0);
                    out.push(code);
                    i = j;
                    continue;
                }
            }
            out.extend_from_slice(&data[i..j]);
            i = j;
            continue;
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

fn undo_word_dict(data: &[u8], words: &[Vec<u8>]) -> crate::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        let b = data[i];
        if b != 0 {
            out.push(b);
            i += 1;
            continue;
        }
        if i + 1 >= data.len() {
            return Err(crate::format_err("truncated word-dict escape"));
        }
        let code = data[i + 1];
        if code == 0xFF {
            out.push(0);
        } else if let Some(w) = words.get(code as usize) {
            out.extend_from_slice(w);
        } else {
            return Err(crate::format_err("word-dict index out of range"));
        }
        i += 2;
    }
    Ok(out)
}

/// Build a per-chunk word dictionary from the chunk's most profitable words.
pub fn word_dict_gate(data: &[u8]) -> Option<Filter> {
    use std::collections::HashMap;
    if data.len() < 4096 {
        return None;
    }
    let sample = &data[..data.len().min(1 << 20)];
    let printable = sample
        .iter()
        .filter(|&&b| b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\r' || b == b'\t')
        .count();
    if printable * 4 < sample.len() * 3 {
        return None;
    }
    let mut counts: HashMap<&[u8], u64> = HashMap::new();
    let mut i = 0usize;
    while i < sample.len() {
        if !is_word_byte(sample[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < sample.len() && is_word_byte(sample[j]) {
            j += 1;
        }
        if j - i >= 3 {
            *counts.entry(&sample[i..j]).or_default() += 1;
        }
        i = j;
    }
    let mut scored: Vec<(u64, &[u8])> = counts
        .into_iter()
        .filter_map(|(w, n)| {
            let saving = (w.len() as u64).saturating_sub(2).saturating_mul(n);
            let cost = w.len() as u64 + 1;
            (saving > cost.saturating_add(1) && n >= 2).then_some((saving.saturating_sub(cost), w))
        })
        .collect();
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1)));
    let projected: u64 = scored.iter().take(255).map(|(s, _)| *s).sum();
    if projected.saturating_mul(50) < sample.len() as u64 {
        return None;
    }
    let words: Vec<Vec<u8>> = scored
        .into_iter()
        .take(255)
        .map(|(_, w)| w.to_vec())
        .collect();
    if words.len() < 8 {
        return None;
    }
    Some(Filter::WordDict(std::sync::Arc::new(words)))
}

/// Candidate gate for [`Filter::WordToken`]. The trial is the verdict.
pub fn word_token_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 {
        return None;
    }
    let sample = &data[..data.len().min(64 << 10)];
    let printable = sample
        .iter()
        .filter(|&&b| b.is_ascii_graphic() || b == b' ' || b == b'\n' || b == b'\r' || b == b'\t')
        .count();
    if printable * 4 < sample.len() * 3 {
        return None;
    }
    let map = word_map();
    let mut hits = 0usize;
    let mut saving = 0usize;
    let mut i = 0usize;
    while i < sample.len() {
        if !is_word_byte(sample[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < sample.len() && is_word_byte(sample[j]) {
            j += 1;
        }
        if j - i >= 3 && map.contains_key(&sample[i..j]) {
            hits += 1;
            saving += (j - i).saturating_sub(2);
        }
        i = j;
    }
    // The 2 MiB trial is the verdict. The gate only rejects non-text-like data; a
    // stricter word/savings threshold was measured to under-fire on real prose.
    let _ = (hits, saving);
    Some(Filter::WordToken)
}

/// Exact inverse of [`apply_prefix_split`].
fn undo_prefix_split(
    data: &[u8],
    width: usize,
    rows: usize,
    head: usize,
    tail: usize,
    mask: &[u8],
) -> crate::Result<Vec<u8>> {
    if width == 0 || width > 4096 || rows < 2 || head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("prefix split layout outside chunk"));
    }
    let want_mask = rows.div_ceil(8);
    if !mask.is_empty() && mask.len() != want_mask {
        return Err(crate::format_err("prefix split mask length mismatch"));
    }
    let all_long = mask.is_empty();
    let mut long = 0usize;
    for i in 0..rows {
        if all_long || mask[i / 8] & (1 << (i % 8)) != 0 {
            long += 1;
        }
    }
    let pre_start = head + mask.len();
    let pre_bytes = width
        .checked_mul(long)
        .ok_or_else(|| crate::format_err("prefix split size overflow"))?;
    let pre_end = pre_start
        .checked_add(pre_bytes)
        .ok_or_else(|| crate::format_err("prefix split end overflow"))?;
    if pre_end > data.len() - tail {
        return Err(crate::format_err("prefix split block outside chunk"));
    }
    let pre = &data[pre_start..pre_end];
    let rem = &data[pre_end..data.len() - tail];
    let parts: Vec<&[u8]> = rem.split(|&b| b == b'\n').collect();
    if parts.len() != rows + 1 || !parts[rows].is_empty() {
        return Err(crate::format_err(
            "prefix split remainder row count mismatch",
        ));
    }
    let mut out = Vec::with_capacity(data.len() - mask.len());
    out.extend_from_slice(&data[..head]);
    let mut pi = 0usize;
    for (i, part) in parts.iter().take(rows).enumerate() {
        if all_long || mask[i / 8] & (1 << (i % 8)) != 0 {
            out.extend_from_slice(&pre[pi..pi + width]);
            pi += width;
        }
        out.extend_from_slice(part);
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    Ok(out)
}

/// Split a chunk into the partial first line (`head`), complete lines, and the
/// partial last line (`tail`), and record the leading-space count of each
/// complete line.
///
/// Returns `None` when the chunk has fewer than two complete lines, when no
/// line has leading spaces, or when any line's indent exceeds 255.
fn indent_layout(data: &[u8]) -> Option<(usize, usize, usize, Vec<u8>)> {
    let first_nl = data.iter().position(|&b| b == b'\n')?;
    let last_nl = data.iter().rposition(|&b| b == b'\n')?;
    if last_nl <= first_nl {
        return None;
    }
    let head = first_nl + 1;
    let tail = data.len() - (last_nl + 1);
    let region = &data[head..=last_nl];
    let mut rows = 0usize;
    let mut any = false;
    let mut mask: Vec<u8> = Vec::new();
    let mut start = 0usize;
    for (i, &b) in region.iter().enumerate() {
        if b != b'\n' {
            continue;
        }
        let line = &region[start..i];
        let mut indent = 0u8;
        while indent < 255 && indent < line.len() as u8 && line[indent as usize] == b' ' {
            indent += 1;
        }
        if indent > 0 {
            any = true;
        }
        mask.push(indent);
        rows += 1;
        start = i + 1;
    }
    if rows < 2 || !any {
        return None;
    }
    Some((head, rows, tail, mask))
}

/// Candidate gate for [`Filter::IndentStrip`]. The trial is still the verdict;
/// this only rejects chunks that are not line-oriented enough to bother with.
pub fn indent_strip_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 || data.len() > u32::MAX as usize {
        return None;
    }
    if data.iter().filter(|&&b| b == b'\n').count() < 8 {
        return None;
    }
    let (head, rows, tail, mask) = indent_layout(data)?;
    Some(Filter::IndentStrip {
        rows: rows as u32,
        head: head as u32,
        tail: tail as u32,
        mask,
    })
}

/// Build a concrete [`Filter::IndentStrip`] for `data`, or
/// `None` when the layout cannot support it.
pub(crate) fn indent_filter_for(data: &[u8]) -> Option<Filter> {
    indent_layout(data).map(|(head, rows, tail, mask)| Filter::IndentStrip {
        rows: rows as u32,
        head: head as u32,
        tail: tail as u32,
        mask,
    })
}

/// Strip leading spaces from every complete line, storing the counts in `mask`.
/// The partial first/last lines (`head`/`tail`) are copied verbatim.
fn apply_indent_strip(data: &[u8], rows: usize, head: usize, tail: usize, mask: &[u8]) -> Vec<u8> {
    let (h, r, t, m) = match indent_layout(data) {
        Some(v) => v,
        None => return data.to_vec(),
    };
    let _ = (rows, head, tail, mask);
    let last_nl = data.len() - t - 1;
    let region = &data[h..=last_nl];
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..h]);
    for (i, line) in region.split(|&b| b == b'\n').take(r).enumerate() {
        let indent = m[i] as usize;
        out.extend_from_slice(&line[indent..]);
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - t..]);
    debug_assert_eq!(
        out.len(),
        data.len() - m.iter().map(|&n| n as usize).sum::<usize>()
    );
    out
}

/// Exact inverse of [`apply_indent_strip`].
fn undo_indent_strip(
    data: &[u8],
    rows: usize,
    head: usize,
    tail: usize,
    mask: &[u8],
) -> crate::Result<Vec<u8>> {
    if rows < 2 || head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("indent layout outside chunk"));
    }
    if mask.len() != rows {
        return Err(crate::format_err("indent mask length mismatch"));
    }
    let mid = &data[head..data.len() - tail];
    let parts: Vec<&[u8]> = mid.split(|&b| b == b'\n').collect();
    if parts.len() != rows + 1 || !parts[rows].is_empty() {
        return Err(crate::format_err("indent remainder row count mismatch"));
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&data[..head]);
    for (i, part) in parts[..rows].iter().enumerate() {
        for _ in 0..mask[i] {
            out.push(b' ');
        }
        out.extend_from_slice(part);
        out.push(b'\n');
    }
    out.extend_from_slice(&data[data.len() - tail..]);
    Ok(out)
}

/// Detect x86 code worth trying [`Filter::X86Bcj`] on.
///
/// ELF and PE headers are the strong signal, but only chunk zero has them. Later
/// chunks fall back to E8/E9 density: x86 call/jmp opcodes are ~1-2% of an
/// executable's bytes, versus ~0.8% for uniform random data and ~0.002% for
/// text. The trial is still the verdict, so a false positive costs one 64 KiB
/// encode.
pub fn x86_bcj_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 4096 {
        return None;
    }
    let table = find_func_table(data);
    let with_table = |flags: u8| {
        let (tab, tab_n) = table.unwrap_or((0, 0));
        let flags = flags | if table.is_some() { X86_TABLE } else { 0 };
        (flags != 0).then_some(Filter::X86Ex {
            flags,
            bits: 26,
            tab,
            tab_n,
        })
    };
    let magic = data.starts_with(b"\x7fELF") || data.starts_with(b"MZ");
    if magic {
        return with_table(X86_CALL | X86_RIP);
    }
    let sample = &data[..data.len().min(64 << 10)];
    let mut branches = 0usize;
    let mut i = 0usize;
    while i + 4 < sample.len() {
        if sample[i] == 0xE8 || sample[i] == 0xE9 {
            branches += 1;
            i += 5;
        } else {
            i += 1;
        }
    }
    if branches * 1000 >= sample.len() * 9 {
        with_table(X86_CALL | X86_RIP)
    } else {
        with_table(0)
    }
}

/// Detect fixed-record data by finding a record size that divides the data
/// evenly (after a small head/tail) and yields skewed byte columns.
pub fn record_transpose_gate(data: &[u8]) -> Option<Filter> {
    if data.len() < 8192 || data.len() > u32::MAX as usize {
        return None;
    }
    // Look for record sizes that divide the data evenly (after head/tail).
    // GHCN is 270 bytes; other weather data is similar.
    const CANDIDATE_SIZES: &[u32] = &[270, 180, 200, 272, 276, 280, 288, 290, 300, 360];
    for &rec in CANDIDATE_SIZES {
        if !(2..=65536).contains(&rec) {
            continue;
        }
        // Try to find head/tail that make the middle an exact multiple of rec.
        // We check the data as-is first (head=0, tail=len%rec).
        let body_len = data.len().min(data.len() / rec as usize * rec as usize);
        if body_len < 2 * rec as usize {
            continue;
        }
        let rows = body_len / rec as usize;
        if rows < 8 {
            continue;
        }
        let head = (data.len() - body_len) / 2;
        let tail = data.len() - body_len - head;
        // Quick column entropy check on a sample: the first column should be
        // very low entropy if this is a real fixed record.
        let sample_rows = rows.min(1024);
        let mut col0 = vec![0u8; sample_rows];
        for i in 0..sample_rows {
            col0[i] = data[head + i * rec as usize];
        }
        let mut hist = [0u32; 256];
        for &b in &col0 {
            hist[b as usize] += 1;
        }
        let ent = hist
            .iter()
            .filter(|&&c| c > 0)
            .map(|&c| {
                let p = c as f64 / sample_rows as f64;
                -p * p.log2()
            })
            .sum::<f64>();
        if ent < 3.0 {
            // Low entropy in first column = good candidate
            return Some(Filter::RecordTranspose {
                head: head as u32,
                rows: rows as u32,
                record_size: rec,
                tail: tail as u32,
            });
        }
    }
    None
}

/// Range-checked x86 address conversion, both directions (`enc` adds the
/// position, decode subtracts it).
///
/// Each recognised instruction is a window `[i, i + head + 4)`: opcode bytes
/// that are never modified, then a 32-bit operand. When the opcode bytes match,
/// the whole window is skipped whether or not the operand converts, and the
/// conversion decision reads only bytes inside the window. Earlier windows end
/// before `i`, so encode and decode see identical bytes at every decision and
/// walk the same windows. An operand converts only when it sign-extends from
/// `bits` bits; the result is reduced mod `2^bits` and sign-extended again, so
/// the converted value passes the same test (a bijection on that set).
fn x86_ex(data: &[u8], flags: u8, bits: u8, tab: usize, tab_n: usize, enc: bool) -> Vec<u8> {
    let mut out = data.to_vec();
    let n = out.len();
    // The table region is outside every code window: no window may overlap it.
    let (tab, tab_end) = if flags & X86_TABLE != 0 && tab + 12 * tab_n <= n {
        func_table(&mut out, tab, tab_n, enc);
        (tab, tab + 12 * tab_n)
    } else {
        (n, n)
    };
    let sh = 32 - bits as u32;
    let fits = |v: u32| (((v << sh) as i32) >> sh) as u32 == v;
    // Bytes that can start a window under `flags`; any other byte only advances by one
    // (inside the table too: the next window-starting byte there jumps to its end).
    let mut hot = [false; 256];
    for (b, h) in hot.iter_mut().enumerate() {
        *h = (flags & X86_CALL != 0 && (b == 0xE8 || b == 0xE9))
            || (flags & X86_RIP != 0 && (b & 0xF0 == 0x40 || RIP_OP[b] != 0));
    }
    let mut i = 0usize;
    while i + 5 <= n {
        let b = out[i];
        if !hot[b as usize] {
            i += 1;
            continue;
        }
        let head = if flags & X86_CALL != 0 && (b == 0xE8 || b == 0xE9) {
            1
        } else if flags & X86_RIP != 0 {
            rip_head(&out[i..])
        } else {
            0
        };
        if i >= tab && i < tab_end {
            i = tab_end;
            continue;
        }
        if head == 0 || i + head + 4 > n || (i < tab && i + head + 4 > tab) {
            i += 1;
            continue;
        }
        let o = i + head;
        let v = u32::from_le_bytes([out[o], out[o + 1], out[o + 2], out[o + 3]]);
        if fits(v) {
            let pos = (o + 4) as u32;
            let w = if enc {
                v.wrapping_add(pos)
            } else {
                v.wrapping_sub(pos)
            };
            let w = (((w << sh) as i32) >> sh) as u32;
            out[o..o + 4].copy_from_slice(&w.to_le_bytes());
        }
        i = o + 4;
    }
    out
}

/// Find the longest run of 12-byte `(begin, end, unwind)` RVA records that is
/// sorted and non-overlapping (the PE `.pdata` exception table), as
/// `(start, count)`. Records start 4-aligned in a chunk because sections are
/// file-aligned and chunks 64 KiB-aligned.
pub fn find_func_table(data: &[u8]) -> Option<(u32, u32)> {
    const MIN_RECORDS: usize = 256;
    let rd = |p: usize| u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
    let ok = |p: usize| {
        let (b, e) = (rd(p), rd(p + 4));
        b < e && e - b < 1 << 20 && rd(p + 8) != 0
    };
    let mut best = (0usize, 0usize);
    for phase in [0usize, 4, 8] {
        let mut p = phase;
        let mut run_start = p;
        let mut run = 0usize;
        while p + 12 <= data.len() {
            let chained = run > 0 && {
                let prev_e = rd(p - 8);
                let b = rd(p);
                b >= prev_e && b - prev_e < 1 << 16
            };
            if ok(p) && (run == 0 || chained) {
                if run == 0 {
                    run_start = p;
                }
                run += 1;
            } else if ok(p) {
                run_start = p;
                run = 1;
            } else {
                run = 0;
            }
            if run > best.1 {
                best = (run_start, run);
            }
            p += 12;
        }
    }
    (best.1 >= MIN_RECORDS).then_some((best.0 as u32, best.1 as u32))
}

/// `begin -= previous end`, `end -= begin` over the table; `unwind` stays.
fn func_table(data: &mut [u8], start: usize, count: usize, enc: bool) {
    let mut prev_e = 0u32;
    for k in 0..count {
        let p = start + 12 * k;
        let rd = |q: usize, d: &[u8]| u32::from_le_bytes([d[q], d[q + 1], d[q + 2], d[q + 3]]);
        let (b, e) = (rd(p, data), rd(p + 4, data));
        let (nb, ne, end) = if enc {
            (b.wrapping_sub(prev_e), e.wrapping_sub(b), e)
        } else {
            let b = b.wrapping_add(prev_e);
            let e = e.wrapping_add(b);
            (b, e, e)
        };
        data[p..p + 4].copy_from_slice(&nb.to_le_bytes());
        data[p + 4..p + 8].copy_from_slice(&ne.to_le_bytes());
        prev_e = end;
    }
}

/// `RIP_OP[b]`: 1 = one-byte opcode with a ModRM, 2 = `0F` escape, 3 = `FF` group.
const RIP_OP: [u8; 256] = {
    let mut t = [0u8; 256];
    let ones = [
        0x8B, 0x89, 0x8D, 0x3B, 0x39, 0x03, 0x01, 0x2B, 0x29, 0x33, 0x31, 0x23, 0x21, 0x0B, 0x09,
        0x85, 0x87, 0x63, 0x88, 0x8A, 0x38, 0x3A, 0x80, 0x81, 0x83, 0xC6, 0xC7,
    ];
    let mut k = 0;
    while k < ones.len() {
        t[ones[k] as usize] = 1;
        k += 1;
    }
    t[0x0F] = 2;
    t[0xFF] = 3;
    t
};

/// Second bytes of the `0F xx` opcodes with a ModRM that [`rip_head`] accepts.
const RIP_0F: [bool; 256] = {
    let mut t = [false; 256];
    let ops = [
        0x10, 0x11, 0x28, 0x29, 0xB6, 0xB7, 0xBE, 0xBF, 0x2E, 0x2F, 0x58, 0x59, 0x5C, 0x5E, 0x54,
        0x57, 0x6F, 0x7F, 0x18, 0x1F,
    ];
    let mut k = 0;
    while k < ops.len() {
        t[ops[k] as usize] = true;
        k += 1;
    }
    t
};

/// Length of the opcode bytes before a `[rip+disp32]` operand at `p[0]`, or 0.
/// Table-driven: it runs on every byte of x86 code, and the opcode `match` was the
/// filter's hot spot.
#[inline(always)]
fn rip_head(p: &[u8]) -> usize {
    let rex = (p[0] & 0xF0 == 0x40) as usize;
    let q = &p[rex..];
    if q.len() < 3 {
        return 0;
    }
    let op_len = match RIP_OP[q[0] as usize] {
        0 => return 0,
        1 => 1,
        2 if RIP_0F[q[1] as usize] => 2,
        3 if matches!(q[1], 0x15 | 0x25 | 0x35) => return rex + 2,
        _ => return 0,
    };
    if q[op_len] & 0xC7 != 0x05 {
        return 0;
    }
    rex + op_len + 1
}

/// Add the instruction position to every E8/E9 relative operand.
fn apply_x86_bcj(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut i = 0usize;
    while i + 4 < out.len() {
        if out[i] == 0xE8 || out[i] == 0xE9 {
            let v = u32::from_le_bytes([out[i + 1], out[i + 2], out[i + 3], out[i + 4]]);
            let v = v.wrapping_add((i + 5) as u32);
            out[i + 1..i + 5].copy_from_slice(&v.to_le_bytes());
            i += 5;
        } else {
            i += 1;
        }
    }
    out
}

/// Exact inverse of [`apply_x86_bcj`].
fn undo_x86_bcj(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    let mut i = 0usize;
    while i + 4 < out.len() {
        if out[i] == 0xE8 || out[i] == 0xE9 {
            let v = u32::from_le_bytes([out[i + 1], out[i + 2], out[i + 3], out[i + 4]]);
            let v = v.wrapping_sub((i + 5) as u32);
            out[i + 1..i + 5].copy_from_slice(&v.to_le_bytes());
            i += 5;
        } else {
            i += 1;
        }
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
        let score = ((distinct as u64) << 32) | (u64::MAX - dupes);
        if score < best_score {
            best_score = score;
            best = d;
        }
    }
    best
}

/// Marker that starts a delta-coded number field (see [`Filter::NumDelta`]).
const NUM_DELTA_MARK: u8 = 0x01;

/// Parse a canonical decimal `-?D+(.D+)?` into (mantissa, decimals).
/// Canonical means [`fmt_num`] gives the same bytes back: no leading zero
/// unless the integer part is exactly `0`, no `-0`, at most 18 bytes.
#[inline]
fn parse_num(f: &[u8]) -> Option<(i64, u8)> {
    let (neg, body) = match f.first() {
        Some(b'-') => (true, &f[1..]),
        _ => (false, f),
    };
    if body.is_empty() || body.len() > 18 || (body[0] == b'0' && body.len() > 1 && body[1] != b'.')
    {
        return None;
    }
    let mut m: i64 = 0;
    let mut dot = usize::MAX;
    for (i, &c) in body.iter().enumerate() {
        let v = c.wrapping_sub(b'0');
        if v < 10 {
            m = m * 10 + v as i64;
        } else if c == b'.' && dot == usize::MAX && i > 0 {
            dot = i;
        } else {
            return None;
        }
    }
    let d = if dot == usize::MAX {
        0
    } else if dot + 1 == body.len() {
        return None;
    } else {
        (body.len() - dot - 1) as u8
    };
    if neg && m == 0 {
        return None;
    }
    Some((if neg { -m } else { m }, d))
}

/// Inverse of [`parse_num`] for canonical pairs. Built right to left in one buffer
/// and appended with a single copy (it runs once per delta-coded field on decode).
#[inline]
fn fmt_num(m: i64, d: u8, out: &mut Vec<u8>) {
    let mut buf = [0u8; 48];
    let mut i = buf.len();
    let mut v = m.unsigned_abs();
    for _ in 0..d {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
    }
    if d > 0 {
        i -= 1;
        buf[i] = b'.';
    }
    // At least one integer digit.
    loop {
        i -= 1;
        buf[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    if m < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    out.extend_from_slice(&buf[i..]);
}

#[inline]
fn fmt_int(v: i64, out: &mut Vec<u8>) {
    fmt_num(v, 0, out);
}

/// Body bounds of a CSV field: a trailing CR and one pair of wrapping quotes
/// are outside it, so a quoted number is still a number. Both sides use this,
/// so it only needs to be deterministic, not a real CSV parser.
#[inline]
fn field_parts(f: &[u8]) -> (usize, usize) {
    let mut end = f.len();
    if end > 0 && f[end - 1] == b'\r' {
        end -= 1;
    }
    if end >= 2 && f[0] == b'"' && f[end - 1] == b'"' {
        (1, end - 1)
    } else {
        (0, end)
    }
}

/// End of the field starting at `i`: the next `,` or `\n`, or the input end.
#[inline]
fn field_end(data: &[u8], i: usize) -> usize {
    data[i..]
        .iter()
        .position(|&b| b == b',' || b == b'\n')
        .map_or(data.len(), |p| i + p)
}

/// Row-to-row numeric delta per CSV column (idea 41). Every field that is a
/// canonical number with the same decimal count as the last number in its
/// column becomes `MARK delta` when that is not longer. Columns are counted
/// by commas per line, so a partial first line only shifts its own columns;
/// the decoder walks the same lines and rebuilds the same state.
fn apply_num_delta(data: &[u8], modes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut prev: Vec<Option<(i64, u8)>> = Vec::new();
    // Last coded delta per column, the base of a second-order delta (idea 50).
    let mut prevd: Vec<Option<i64>> = Vec::new();
    let mut tmp = Vec::with_capacity(24);
    let (mut i, mut j) = (0usize, 0usize);
    while i <= data.len() {
        let e = field_end(data, i);
        let f = &data[i..e];
        if prev.len() <= j {
            prev.resize(j + 1, None);
            prevd.resize(j + 1, None);
        }
        let mode = modes.get(j).copied().unwrap_or(1);
        let (a, b) = field_parts(f);
        let mut coded = false;
        if let Some((m, d)) = parse_num(&f[a..b]) {
            if let Some((pm, pd)) = prev[j].replace((m, d)) {
                if pd == d && mode > 0 {
                    let dl = m - pm;
                    let v = match prevd[j] {
                        Some(p) if mode == 2 => dl - p,
                        _ => dl,
                    };
                    tmp.clear();
                    tmp.push(NUM_DELTA_MARK);
                    fmt_int(v, &mut tmp);
                    if tmp.len() <= b - a {
                        prevd[j] = Some(dl);
                        out.extend_from_slice(&f[..a]);
                        out.extend_from_slice(&tmp);
                        out.extend_from_slice(&f[b..]);
                        coded = true;
                    }
                }
            }
        }
        if !coded {
            prevd[j] = None;
            out.extend_from_slice(f);
        }
        if e == data.len() {
            break;
        }
        out.push(data[e]);
        j = if data[e] == b'\n' { 0 } else { j + 1 };
        i = e + 1;
    }
    out
}

/// Exact inverse of [`apply_num_delta`]; corrupt deltas are errors.
/// Decoder state of the numeric delta: per column the last number and the last delta.
struct NumUndo<'m> {
    modes: &'m [u8],
    prev: Vec<Option<(i64, u8)>>,
    prevd: Vec<Option<i64>>,
}

impl NumUndo<'_> {
    /// Undo one field of column `j` into `out`.
    #[inline(always)]
    fn field(&mut self, f: &[u8], j: usize, out: &mut Vec<u8>) -> crate::Result<()> {
        let bad = || crate::format_err("corrupt numeric delta");
        if self.prev.len() <= j {
            self.prev.resize(j + 1, None);
            self.prevd.resize(j + 1, None);
        }
        let (a, b) = field_parts(f);
        let body = &f[a..b];
        if body.first() == Some(&NUM_DELTA_MARK) {
            let Some((v, 0)) = parse_num(&body[1..]) else {
                return Err(bad());
            };
            let dl = match self.prevd[j] {
                Some(p) if self.modes.get(j).copied().unwrap_or(1) == 2 => {
                    v.checked_add(p).ok_or_else(bad)?
                }
                _ => v,
            };
            self.prevd[j] = Some(dl);
            let (pm, pd) = self.prev[j].ok_or_else(bad)?;
            let m = pm.checked_add(dl).ok_or_else(bad)?;
            if m.unsigned_abs() >= 1_000_000_000_000_000_000 {
                return Err(bad());
            }
            self.prev[j] = Some((m, pd));
            out.extend_from_slice(&f[..a]);
            fmt_num(m, pd, out);
            out.extend_from_slice(&f[b..]);
        } else {
            self.prevd[j] = None;
            if let Some(p) = parse_num(body) {
                self.prev[j] = Some(p);
            }
            out.extend_from_slice(f);
        }
        Ok(())
    }

    /// Undo the fields of `d` in order, starting at column `j`. Row-major (`col` false):
    /// `,` moves to the next column and `\n` back to column 0. One column (`col` true):
    /// `j` stays. The field after the last separator is only undone when `d` ends the
    /// stream (`end`), as the encoder saw it. Returns the column after `d`.
    fn walk(
        &mut self,
        d: &[u8],
        mut j: usize,
        col: bool,
        end: bool,
        out: &mut Vec<u8>,
    ) -> crate::Result<usize> {
        let mut i = 0usize;
        while i < d.len() || (end && i == d.len()) {
            let e = field_end(d, i);
            self.field(&d[i..e], j, out)?;
            if e == d.len() {
                break;
            }
            out.push(d[e]);
            if !col {
                j = if d[e] == b'\n' { 0 } else { j + 1 };
            }
            i = e + 1;
        }
        Ok(j)
    }
}

fn undo_num_delta(data: &[u8], modes: &[u8]) -> crate::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 2);
    let mut st = NumUndo {
        modes,
        prev: Vec::new(),
        prevd: Vec::new(),
    };
    st.walk(data, 0, false, true, &mut out)?;
    Ok(out)
}

/// [`undo_num_delta`] over a [`Filter::CsvTranspose`] layout, before the transpose is
/// undone: each column's fields are contiguous there, so its delta state and branch
/// pattern stay put (row-major, every field switched column and mispredicted). Columns
/// are independent and each keeps its row order, so the result is the same.
fn undo_num_delta_csv(
    data: &[u8],
    head: usize,
    rows: usize,
    cols: usize,
    tail: usize,
    modes: &[u8],
) -> crate::Result<Vec<u8>> {
    if head > data.len() || tail > data.len() - head {
        return Err(crate::format_err("csv layout outside chunk"));
    }
    let mut out = Vec::with_capacity(data.len() + data.len() / 2);
    let mut st = NumUndo {
        modes,
        prev: Vec::new(),
        prevd: Vec::new(),
    };
    // The head is whole lines, so the region starts at column 0.
    if st.walk(&data[..head], 0, false, false, &mut out)? != 0 {
        return Err(crate::format_err("corrupt numeric delta"));
    }
    let new_head = out.len();
    let mid = &data[head..data.len() - tail];
    let mut parts = mid.split(|&b| b == 0);
    for j in 0..cols {
        let part = parts
            .next()
            .ok_or_else(|| crate::format_err("csv column count mismatch"))?;
        st.walk(part, j, true, true, &mut out)?;
        out.push(0);
    }
    if parts.next() != Some(&[][..]) || parts.next().is_some() {
        return Err(crate::format_err("csv column count mismatch"));
    }
    let mid_end = out.len();
    st.walk(&data[data.len() - tail..], 0, false, true, &mut out)?;
    let new_tail = out.len() - mid_end;
    undo_csv_transpose(&out, new_head, rows, cols, new_tail)
}

/// Order-1 byte entropy in bits, the cost proxy [`choose_num_modes`] ranks
/// column codings by. `pair` is a reusable 64K scratch table.
fn order1_bits(s: &[u8], pair: &mut [u32], ctx: &mut [u32; 256]) -> f64 {
    pair.fill(0);
    ctx.fill(0);
    for w in s.windows(2) {
        pair[(w[0] as usize) << 8 | w[1] as usize] += 1;
        ctx[w[0] as usize] += 1;
    }
    let mut bits = 0.0;
    for (k, &n) in pair.iter().enumerate() {
        if n > 0 {
            bits -= n as f64 * (n as f64 / ctx[k >> 8] as f64).log2();
        }
    }
    bits
}

/// Per-column delta order (idea 50): code a sample with every order and keep,
/// per column, the order whose fields have the lowest order-1 entropy.
fn choose_num_modes(data: &[u8]) -> Vec<u8> {
    const SAMPLE: usize = 1 << 20;
    let sample = &data[..data.len().min(SAMPLE)];
    let mut cols: Vec<[Vec<u8>; 3]> = Vec::new();
    for mode in 0..3u8 {
        let coded = if mode == 0 {
            sample.to_vec()
        } else {
            apply_num_delta(sample, &[mode; 512])
        };
        let (mut i, mut j) = (0usize, 0usize);
        while i <= coded.len() {
            let e = field_end(&coded, i);
            if cols.len() <= j {
                cols.resize_with(j + 1, Default::default);
            }
            let c = &mut cols[j][mode as usize];
            c.extend_from_slice(&coded[i..e]);
            c.push(b',');
            if e == coded.len() {
                break;
            }
            j = if coded[e] == b'\n' { 0 } else { j + 1 };
            i = e + 1;
        }
    }
    let mut pair = vec![0u32; 1 << 16];
    let mut ctx = [0u32; 256];
    let mut modes: Vec<u8> = cols
        .iter()
        .map(|c| {
            let cost: Vec<f64> = c
                .iter()
                .map(|s| order1_bits(s, &mut pair, &mut ctx))
                .collect();
            (0..3u8)
                .min_by(|&a, &b| cost[a as usize].total_cmp(&cost[b as usize]))
                .unwrap_or(1)
        })
        .collect();
    modes.truncate(512);
    modes
}

/// Candidate: numeric column delta under a CSV transpose. Needs a CSV the
/// transpose gate accepts and no marker byte in the chunk.
pub fn num_delta_gate(data: &[u8]) -> Option<Filter> {
    if data.contains(&NUM_DELTA_MARK) {
        return None;
    }
    csv_transpose_gate(data)?;
    let modes = choose_num_modes(data);
    let inner = csv_transpose_gate(&apply_num_delta(data, &modes))?;
    Some(Filter::NumDelta(
        std::sync::Arc::new(modes),
        Box::new(inner),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn num_delta_over_csv_transpose_round_trips() {
        // Partial head and tail lines (quoted), CRLF, empty fields, both delta orders.
        let mut data = b"7,\"1.5\",x\n".to_vec();
        for r in 0..600i64 {
            let q = if r % 7 == 0 {
                String::new()
            } else {
                format!("{}", r * r - 50)
            };
            data.extend_from_slice(format!("{r},{}.{},{q}\r\n", 10 + r / 3, r % 10).as_bytes());
        }
        data.extend_from_slice(b"601,\"2");
        let modes = choose_num_modes(&data);
        for m in [modes.clone(), vec![2; 3], vec![1; 3]] {
            let coded = apply_num_delta(&data, &m);
            assert!(coded.contains(&NUM_DELTA_MARK));
            let Some(Filter::CsvTranspose {
                head,
                rows,
                cols,
                tail,
            }) = csv_transpose_gate(&coded)
            else {
                panic!("no csv layout");
            };
            let f = Filter::NumDelta(
                std::sync::Arc::new(m.clone()),
                Box::new(Filter::CsvTranspose {
                    head,
                    rows,
                    cols,
                    tail,
                }),
            );
            let t = f.apply(&data);
            assert_eq!(f.undo(&t).unwrap(), data);
            assert_eq!(undo_num_delta(&coded, &m).unwrap(), data);
            for cut in [1, t.len() / 2, t.len() - 1] {
                let _ = f.undo(&t[..cut]);
            }
        }
    }

    #[test]
    fn num_delta_round_trips_and_rejects_corruption() {
        let data =
            b"x,1.5,\"7\",a\r\n2,1.75,\"9\",-0.5\r\n3,1.80,\"10\",0.25\r\n4,,\"-3\",007\n5,9";
        let t = apply_num_delta(data, &[]);
        assert!(t.contains(&NUM_DELTA_MARK));
        assert_eq!(undo_num_delta(&t, &[]).unwrap(), data);
        for v in ["0", "-0", "0.0", "-0.5", "12.300", "01", "1.", ".5", "-"] {
            let p = parse_num(v.as_bytes());
            if let Some((m, d)) = p {
                let mut o = Vec::new();
                fmt_num(m, d, &mut o);
                assert_eq!(o, v.as_bytes());
            }
        }
        assert!(undo_num_delta(b"\x011", &[]).is_err());
        assert!(undo_num_delta(b"5\n\x01x", &[]).is_err());
        assert!(undo_num_delta(b"999999999999999999\n\x019", &[]).is_err());
        // Pseudo-random fields: every shape must round-trip exactly.
        let parts: [&[u8]; 14] = [
            b"0",
            b"-0",
            b"7",
            b"-12",
            b"0.5",
            b"-0.25",
            b"10.000",
            b"007",
            b"1.",
            b"\"3\"",
            b"",
            b"999999999999999999",
            b"-99999999999999999.9",
            b"x",
        ];
        let mut s = 12345u32;
        let mut data = Vec::new();
        for _ in 0..4000 {
            s = s.wrapping_mul(1_103_515_245).wrapping_add(12345);
            data.extend_from_slice(parts[(s >> 16) as usize % parts.len()]);
            data.push(b",,\n"[(s >> 8) as usize % 3]);
        }
        for modes in [&[][..], &[0, 1, 2], &[2, 2, 2, 0, 2]] {
            let t = apply_num_delta(&data, modes);
            assert_eq!(undo_num_delta(&t, modes).unwrap(), data);
        }
        assert!(choose_num_modes(&data).iter().all(|&m| m <= 2));
    }

    #[test]
    fn empty_deint_header_reads_back_as_the_same_transform() {
        let f = Filter::Deint(Box::new(Filter::None));
        let mut h = Vec::new();
        write_filter_header(&f, &mut h);
        let (back, rest) = read_filter_header(&h).expect("readable header");
        assert!(rest.is_empty());
        let data: Vec<u8> = (0..1001u32).map(|i| (i * 7) as u8).collect();
        assert_eq!(back.undo(&f.apply(&data)).unwrap(), data);
    }

    /// Transpose filter without a padded cache (unit tests exercise apply's
    /// recompute path; the gate-built cache path is covered by pipeline
    /// round-trip tests on real data).
    fn tw(width: u32, stride: u32, head: u32) -> Filter {
        Filter::Transpose {
            width,
            stride,
            head,
            padded: std::sync::Arc::new(Vec::new()),
        }
    }

    #[test]
    fn csv_undo_rejects_an_impossible_row_count() {
        let filter = Filter::CsvTranspose {
            head: 0,
            rows: u32::MAX,
            cols: 2,
            tail: 0,
        };
        let err = filter.undo(b"\0\0").unwrap_err();
        assert!(err.to_string().contains("row count"), "{err}");
    }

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
        assert!(
            d_distinct < raw_distinct,
            "delta should concentrate the alphabet: {raw_distinct} -> {d_distinct}"
        );
    }

    #[test]
    fn even_odd_round_trips_for_every_length() {
        for n in 0..=1000usize {
            let data: Vec<u8> = (0..n).map(|i| ((i * 37 + 11) % 256) as u8).collect();
            let t = Filter::EvenOdd.apply(&data);
            assert_eq!(t.len(), data.len(), "length changed at n={n}");
            assert_eq!(Filter::EvenOdd.undo(&t).unwrap(), data, "n={n}");
        }
    }

    #[test]
    fn even_odd_separates_utf16_byte_planes() {
        // UTF-16LE ASCII: the odd plane is all zero, so the transformed stream
        // must have a long zero run and the text must stay contiguous.
        let text = b"Jun 9 06:06:20 combo syslogd 1.4.1: restart.\r\n";
        let mut utf16 = Vec::with_capacity(text.len() * 2 + 2);
        utf16.extend_from_slice(&[0xFF, 0xFE]);
        for &b in text {
            utf16.push(b);
            utf16.push(0);
        }
        let t = Filter::EvenOdd.apply(&utf16);
        assert_eq!(Filter::EvenOdd.undo(&t).unwrap(), utf16);
        assert!(
            t.windows(8).any(|w| w == [0u8; 8]),
            "zero plane should be contiguous"
        );
        assert!(even_odd_gate(&utf16).is_some());
    }

    #[test]
    fn even_odd_gate_rejects_plain_text() {
        let text = b"the quick brown fox jumps over the lazy dog\n".repeat(100);
        assert!(even_odd_gate(&text).is_none());
    }

    #[test]
    fn csv_transpose_round_trips_rows_and_partial_edges() {
        // Header line (head), complete rectangular rows, then a partial row
        // (tail) -- exactly the shape a mid-file chunk has.
        let data = b"country,year,value\nUS,1990,12\nUS,1991,13\nCA,1990,7\nCA,1991,8\nFR,19";
        let (head, rows, cols, tail) = csv_layout(data).expect("layout");
        let f = Filter::CsvTranspose {
            head: head as u32,
            rows: rows as u32,
            cols: cols as u32,
            tail: tail as u32,
        };
        let t = f.apply(data);
        assert_eq!(t.len(), data.len(), "transform must be length-preserving");
        assert_eq!(f.undo(&t).unwrap(), data);
        // And the column layout really is column-major: the US/CA/FR runs
        // must be adjacent in the transformed stream.
        let pos_us = t.windows(2).position(|w| w == b"US").unwrap();
        let pos_ca = t.windows(2).position(|w| w == b"CA").unwrap();
        let pos_fr = t.windows(2).position(|w| w == b"FR").unwrap();
        assert!(pos_us < pos_ca && pos_ca < pos_fr);
    }

    #[test]
    fn csv_transpose_gate_rejects_ragged_and_quoted() {
        assert!(csv_layout(b"a,b\n1,2\n3\n").is_none());
        assert!(csv_layout(b"a,b\n\"x,y\",2\n3,4\n").is_none());
        // Mixed quoting is not the simple shape the byte-preserving transpose
        // understands.
        assert!(csv_layout(b"a,b\n\"1\",2\n\"3\",4\n").is_none());
    }

    #[test]
    fn csv_transpose_round_trips_simple_quoted_rows() {
        let data = b"h1,h2\r\n\"a\",\"b\"\r\n\"c,not-here\",\"d\"\r\n";
        // The embedded comma above is inside a quote but still splits into an
        // extra field, so this row is correctly rejected.
        assert!(csv_layout(data).is_none());

        let data = b"h1,h2\r\n\"a\",\"b\"\r\n\"c\",\"d\"\r\n\"e\",\"f\"\r\n";
        let (head, rows, cols, tail) = csv_layout(data).expect("simple quoted layout");
        let f = Filter::CsvTranspose {
            head: head as u32,
            rows: rows as u32,
            cols: cols as u32,
            tail: tail as u32,
        };
        let t = f.apply(data);
        assert_eq!(t.len(), data.len());
        assert_eq!(f.undo(&t).unwrap(), data);
    }

    #[test]
    fn x86_ex_round_trips_adversarial_bytes() {
        // Dense opcode/prefix bytes and 00/FF high bytes stress the window walk.
        let alphabet = [
            0xE8u8, 0xE9, 0x48, 0x4C, 0x8B, 0x8D, 0x05, 0x0F, 0xFF, 0x15, 0x00, 0x10,
        ];
        let mut x = 0x9E37_79B9u32;
        let data: Vec<u8> = (0..20_000)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                alphabet[(x % alphabet.len() as u32) as usize]
            })
            .collect();
        for flags in 1..=3u8 {
            for bits in [8u8, 24, 26, 32] {
                let f = Filter::X86Ex {
                    flags,
                    bits,
                    tab: 0,
                    tab_n: 0,
                };
                let t = f.apply(&data);
                assert_eq!(f.undo(&t).unwrap(), data, "flags {flags} bits {bits}");
                let mut h = Vec::new();
                write_filter_header(&f, &mut h);
                assert_eq!(read_filter_header(&h).unwrap().0, f);
            }
        }
    }

    #[test]
    fn x86_function_table_is_found_and_round_trips() {
        let mut data = vec![0x90u8; 5000];
        let mut pos = 0x1000u32;
        for k in 0..400u32 {
            let len = 20 + (k * 37) % 300;
            for v in [pos, pos + len, 0x50000 + 8 * k] {
                data.extend_from_slice(&v.to_le_bytes());
            }
            pos += len + 4;
        }
        data.extend_from_slice(&[0xE8, 1, 2, 3, 0, 0xFF, 0x15, 9, 9, 9, 9]);
        data.extend_from_slice(&[0u8; 3000]);
        assert_eq!(find_func_table(&data), Some((5000, 400)));
        let f = x86_bcj_gate(&data).unwrap();
        let t = f.apply(&data);
        assert_ne!(t, data);
        assert_eq!(f.undo(&t).unwrap(), data);
        let mut h = Vec::new();
        write_filter_header(&f, &mut h);
        assert_eq!(read_filter_header(&h).unwrap().0, f);
        assert!(f.undo(&t[..5000]).is_err());
    }

    #[test]
    fn x86_bcj_round_trips_and_rewrites_operands() {
        let mut data = vec![0u8; 4096];
        data[10] = 0xE8;
        data[11..15].copy_from_slice(&0x100u32.to_le_bytes());
        data[100] = 0xE9;
        data[101..105].copy_from_slice(&0x200u32.to_le_bytes());
        let t = Filter::X86Bcj.apply(&data);
        assert_eq!(t.len(), data.len());
        assert_ne!(t, data, "operands should change");
        assert_eq!(Filter::X86Bcj.undo(&t).unwrap(), data);
    }

    #[test]
    fn prefix_transpose_round_trips_long_and_short_lines() {
        // Partial first/last lines (chunk boundaries), a short line that cannot
        // contribute a prefix, and ordinary log rows.
        let data = b"partial-head\n\
2026-01-01 00:00:01 INFO alpha one\n\
2026-01-01 00:00:02 INFO beta two\n\
x\n\
2026-01-01 00:00:03 WARN gamma three\n\
2026-01-01 00:00:04 INFO delta four\n\
partial-tail";
        let f = prefix_filter_for(data, 16).expect("prefix filter");
        let t = f.apply(data);
        let Filter::PrefixTranspose { mask, .. } = &f else {
            unreachable!()
        };
        assert_eq!(t.len(), data.len() + mask.len());
        assert!(!mask.is_empty(), "the short line must be marked");
        assert_eq!(f.undo(&t).unwrap(), data);
        // And the prefix really is column-major: the first prefix byte of
        // every long line forms one run right after the head and mask.
        let base = b"partial-head\n".len() + mask.len();
        assert_eq!(&t[base..base + 4], b"2222");
    }

    #[test]
    fn prefix_transpose_omits_an_all_long_mask() {
        let data = b"h\n\
2026-01-01 00:00:01 INFO alpha one\n\
2026-01-01 00:00:02 INFO beta two\n\
2026-01-01 00:00:03 WARN gamma three\n\
t";
        let f = prefix_filter_for(data, 8).expect("prefix filter");
        let Filter::PrefixTranspose { mask, .. } = &f else {
            unreachable!()
        };
        assert!(mask.is_empty());
        let t = f.apply(data);
        assert_eq!(t.len(), data.len());
        assert_eq!(f.undo(&t).unwrap(), data);
    }

    #[test]
    fn indent_strip_round_trips_mixed_indents_and_partial_edges() {
        // Partial first/last lines (chunk boundaries), mixed indents, and a
        // zero-indent line. Large enough to clear the gate's 4 KiB floor.
        let mut data = b"partial-head\n".to_vec();
        for i in 0..500 {
            data.extend_from_slice(format!("    fn foo{i}() {{\n").as_bytes());
            data.extend_from_slice(format!("        return {i};\n").as_bytes());
            data.extend_from_slice("    }\n".to_string().as_bytes());
            data.extend_from_slice("x\n".to_string().as_bytes());
            data.extend_from_slice(format!("    bar{i}();\n").as_bytes());
        }
        data.extend_from_slice(b"partial-tail");
        let (head, rows, tail, mask) = indent_layout(&data).expect("indent layout");
        assert_eq!(head, b"partial-head\n".len());
        assert_eq!(tail, b"partial-tail".len());
        assert_eq!(rows, 500 * 5);
        assert_eq!(mask.len(), rows);
        assert_eq!(mask[0], 4);
        assert_eq!(mask[1], 8);
        assert_eq!(mask[2], 4);
        assert_eq!(mask[3], 0);
        assert_eq!(mask[4], 4);
        let total_indent: usize = mask.iter().map(|&n| n as usize).sum();
        let f = Filter::IndentStrip {
            rows: rows as u32,
            head: head as u32,
            tail: tail as u32,
            mask,
        };
        let t = f.apply(&data);
        // Indent strip removes the leading spaces, so the output is shorter
        // than the input by exactly the total indent.
        assert_eq!(
            t.len(),
            data.len() - total_indent,
            "indent strip must remove exactly the leading spaces"
        );
        assert_eq!(f.undo(&t).unwrap(), data);
        // The stripped messages must all start at column 0.
        assert_eq!(
            &t[b"partial-head\n".len()..b"partial-head\n".len() + 4],
            b"fn f"
        );
    }

    #[test]
    fn indent_strip_gate_rejects_no_indent() {
        // The gate needs >= 4096 bytes and >= 8 newlines; build a large no-indent
        // sample and a large indented sample.
        let mut no_indent = Vec::new();
        for i in 0..2000 {
            no_indent.extend_from_slice(format!("line {i}: no indent here\n").as_bytes());
        }
        assert!(indent_strip_gate(&no_indent).is_none());
        let mut indented = Vec::new();
        for i in 0..2000 {
            indented.extend_from_slice(format!("    line {i}: indented\n").as_bytes());
        }
        assert!(indent_strip_gate(&indented).is_some());
    }

    #[test]
    fn filter_header_round_trips() {
        let csv = Filter::CsvTranspose {
            head: 17,
            rows: 300,
            cols: 9,
            tail: 4,
        };
        let prefix = Filter::PrefixTranspose {
            width: 16,
            rows: 3,
            head: 1,
            tail: 2,
            mask: vec![0b101],
        };
        let indent = Filter::IndentStrip {
            rows: 3,
            head: 1,
            tail: 2,
            mask: vec![4, 8, 0],
        };
        let wd = Filter::WordDict(std::sync::Arc::new(vec![
            b"the".to_vec(),
            b"quick".to_vec(),
        ]));
        for f in [
            Filter::None,
            Filter::Delta(1),
            Filter::Delta(4),
            Filter::Delta(12),
            Filter::Delta(1 << 20),
            Filter::Numbers(8),
            Filter::EvenOdd,
            csv,
            Filter::X86Bcj,
            prefix,
            indent,
            Filter::WordToken,
            wd,
        ] {
            let mut buf = Vec::new();
            write_filter_header(&f, &mut buf);
            let (back, rest) = read_filter_header(&buf).unwrap();
            assert_eq!(back, f);
            assert!(rest.is_empty());
        }
    }

    #[test]
    fn word_token_roundtrips_and_replaces_words() {
        let data = b"the quick brown fox and the lazy dog\n\0the end";
        let t = Filter::WordToken.apply(data);
        assert!(t.len() < data.len());
        assert_eq!(Filter::WordToken.undo(&t).unwrap(), data);
        assert_eq!(&t[..2], &[0, 0]);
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
        assert_eq!(
            Filter::Delta(4).flag_bits(),
            flag::FILTER_DELTA | flag::FILTER_DELTA_N
        );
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
    fn transpose_round_trips_line_structured_data() {
        // Fixed-stride lines after padding: the transposeGolden path.
        let mut data = Vec::new();
        for i in 1..300 {
            data.extend_from_slice(format!("line {i}: the quick brown fox\n").as_bytes());
        }
        for (w, s, h) in [(5u32, 32u32, 0u32), (8, 40, 0), (5, 32, 7)] {
            let f = tw(w, s, h);
            let t = f.apply(&data);
            assert_eq!(f.undo(&t).unwrap(), data, "w={w} s={s} h={h}");
        }
    }

    #[test]
    fn transpose_round_trips_adversarial_bytes() {
        let cases: Vec<Vec<u8>> = vec![
            vec![],
            b"no newlines no digits".to_vec(),
            vec![0xFF; 64],
            b"\xFF12\n\xFF\x0034\nab\xFFcd\nef".to_vec(),
            b"a\nbb\nccc\ndddd\n".to_vec(), // ragged lines
            b"mid-line start here\nline two here\n".to_vec(),
            {
                let mut v = b"n=".to_vec();
                v.extend(vec![b'7'; 100]); // over-width run stays raw
                v.extend_from_slice(b"\nend\n");
                v
            },
        ];
        for data in &cases {
            for (w, s, h) in [(4u32, 16u32, 0u32), (8, 24, 3)] {
                let f = tw(w, s, h);
                assert_eq!(f.undo(&f.apply(data)).unwrap(), *data, "w={w} s={s} h={h}");
            }
        }
        // Degenerate params are identity on apply, errors on undo.
        assert_eq!(tw(0, 16, 0).apply(b"abc"), b"abc");
        assert_eq!(tw(4, 1, 0).apply(b"abc"), b"abc");
        assert!(tw(0, 16, 0).undo(b"abc").is_err());
        assert!(tw(4, 1, 0).undo(b"abc").is_err());
        assert!(tw(4, 16, 16).undo(b"abc").is_err());
    }

    #[test]
    fn transpose_filter_absorbs_a_utf8_bom() {
        let mut data = vec![0xEF, 0xBB, 0xBF];
        for i in 0..100 {
            data.extend_from_slice(format!("line {i}: payload\n").as_bytes());
        }
        // Width 3 pads the unit and tens digits; the BOM is still part of the
        // padded stream and must become the head, not a ragged first row.
        let f = transpose_filter(&data, 3).expect("transpose after BOM");
        let encoded = f.apply(&data);
        assert_eq!(f.undo(&encoded).unwrap(), data);
        assert!(encoded.len() >= data.len());
    }

    #[test]
    fn transpose_layout_is_head_columns_tail() {
        // Layout shape: head passthrough, then stride columns, then tail.
        // No digits here, so padding is a no-op and lengths are preserved.
        let data = b"HEAD\nabcdefghijABCDEFGHIJklmnopqrstuvwxyz0123456789\ntail!";
        let f = tw(4, 8, 5);
        let t = f.apply(data);
        assert_eq!(&t[..5], b"HEAD\n", "head must pass through verbatim");
        assert_eq!(t.len(), data.len(), "no digits: transpose preserves length");
        // First column byte of each row: rows are the 8-stride matrix.
        let rest = &data[5..];
        let matrix_len = rest.len() - rest.len() % 8;
        let n_rows = matrix_len / 8;
        assert!(n_rows >= 2);
        for (j, &b) in t[5..5 + n_rows].iter().enumerate() {
            assert_eq!(b, rest[j * 8], "column 0 must be row first-bytes");
        }
        assert_eq!(
            &t[t.len() - (rest.len() - matrix_len)..],
            &rest[matrix_len..],
            "tail verbatim"
        );
        assert_eq!(f.undo(&t).unwrap(), data);
    }

    #[test]
    fn transpose_undo_rejects_corrupt_input() {
        let _f = tw(4, 8, 0);
        // Truncated column data still parses structurally (transpose is a
        // permutation) — corruption surfaces in the numbers layer or length
        // checks; direct structural violations must error here.
        assert!(tw(4, 8, 99).undo(b"abc").is_err());
        // Marker garbage inside the rebuilt stream fails in numbers undo:
        // craft filtered bytes whose columns decode to a bad marker field.
        // [FF][8 spaces] is never emitted (zero-length run) — route bytes so
        // a rebuilt row starts with it: single row "FF........" needs stride 9.
        let g = tw(8, 9, 0);
        let mut bad = vec![0xFF];
        bad.extend_from_slice(b"        "); // 8 spaces, no digits
        assert!(g.undo(&bad).is_err());
    }

    #[test]
    fn transpose_header_round_trips() {
        let f = tw(5, 57, 3);
        let mut buf = Vec::new();
        write_filter_header(&f, &mut buf);
        let (back, rest) = read_filter_header(&buf).unwrap();
        assert_eq!(back, f);
        assert!(rest.is_empty());
    }

    #[test]
    fn transpose_header_rejects_garbage() {
        assert!(read_filter_header(&[3]).is_err()); // truncated table
        assert!(read_filter_header(&[3, 0]).is_err()); // width 0
        assert!(read_filter_header(&[3, 5, 0]).is_err()); // truncated stride
        assert!(read_filter_header(&[3, 5, 1]).is_err()); // stride 1
        assert!(read_filter_header(&[3, 5, 16]).is_err()); // truncated head
        assert!(read_filter_header(&[3, 5, 16, 16]).is_err()); // head == stride
        assert!(read_filter_header(&[3, 5, 16, 20]).is_err()); // head > stride
    }

    #[test]
    fn transpose_layout_detects_uniform_stride() {
        // Ten uniform 9-byte lines ("abcdefgh\n") starting at a boundary.
        let mut data = Vec::new();
        for _ in 0..10 {
            data.extend_from_slice(b"abcdefgh\n");
        }
        assert_eq!(transpose_layout(&data), Some((9, 0)));
        // Mid-line start: leading fragment becomes head.
        let mut frag = b"cdefgh\n".to_vec();
        frag.extend_from_slice(&data[9..]);
        assert_eq!(transpose_layout(&frag), Some((9, 7)));
        // Single ragged opener absorbed; ragged middle declines.
        let mut rag = b"xy\n".to_vec();
        rag.extend_from_slice(&data);
        assert_eq!(transpose_layout(&rag), Some((9, 3)));
        let mut mid = data.clone();
        mid.extend_from_slice(b"xyz\n");
        mid.extend_from_slice(&data);
        assert_eq!(transpose_layout(&mid), None);
        // Degenerate inputs decline.
        assert_eq!(transpose_layout(b""), None);
        assert_eq!(transpose_layout(b"no newlines here"), None);
        assert_eq!(transpose_layout(b"one\n"), None);
        assert_eq!(transpose_layout(b"\n\n\n"), None); // stride 1
        assert_eq!(transpose_layout(b"ab\ncd\n"), None); // 2 rows < MIN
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
        assert!(
            d == 1 || d == 2,
            "expected a shallow delta for smooth PCM, got {d}"
        );
    }

    #[test]
    fn best_delta_handles_empty_candidates() {
        assert_eq!(best_delta_distance(b"abc", &[]), 0);
    }

    #[test]
    fn ts_delta_round_trips_narrow_wide_and_garbage() {
        let mut log = Vec::new();
        for i in 0..200u32 {
            let line = format!(
                "03-17 16:{:02}:{:02}.{:03} 99:99:99 x{i}\n",
                i / 60,
                i % 60,
                i * 7 % 1000
            );
            log.extend_from_slice(line.as_bytes());
        }
        log.extend_from_slice(b"12:3x:00 short\n00:00:00,99 tail");
        let wide: Vec<u8> = log.iter().flat_map(|&b| [b, 0]).collect();
        let mut junk = vec![0u8; 5000];
        for (i, b) in junk.iter_mut().enumerate() {
            *b = b"0123456789:.,\n"[(i * 7919) % 14];
        }
        for (d, w) in [(&log, false), (&wide, true), (&junk, false), (&junk, true)] {
            let f = Filter::TsDelta(w, Box::new(Filter::None));
            let enc = f.apply(d);
            assert_eq!(enc.len(), d.len());
            assert_eq!(&f.undo(&enc).unwrap(), d);
            let mut h = Vec::new();
            write_filter_header(&f, &mut h);
            assert_eq!(read_filter_header_at(&h, 0).unwrap().0, f);
        }
        assert_eq!(ts_delta_gate(&log), Some(false));
        assert_eq!(ts_delta_gate(&wide), Some(true));
        assert!(Filter::TsDelta(false, Box::new(Filter::None)).apply(&log) != log);
        assert!(read_filter_header_at(&[150, 2, 0], 0).is_err());
    }
    #[test]
    fn log_template_round_trips_and_rejects_corruption() {
        let mut log = Vec::new();
        for i in 0..300u32 {
            let line = format!(
                "081109 {i:06} INFO blk_{} served  to /10.0.0.{}\n",
                i * 31,
                i % 7
            );
            log.extend_from_slice(line.as_bytes());
        }
        log.extend_from_slice(b"\x01odd \x02tok  \x01 9\n\nno newline at end");
        let mut junk = vec![0u8; 3000];
        for (i, b) in junk.iter_mut().enumerate() {
            *b = b"a1 \n\x01\x02z"[(i * 7919) % 7];
        }
        for d in [&log[..], &junk[..], b"", b"\n", b" "] {
            let enc = Filter::LogTemplate.apply(d);
            assert!(enc.len() <= d.len() * 16 + 64);
            assert_eq!(Filter::LogTemplate.undo(&enc).unwrap(), d);
        }
        assert_eq!(log_template_gate(&log), Some(Filter::LogTemplate));
        let enc = Filter::LogTemplate.apply(&log);
        for cut in [0, 1, 5, enc.len() / 2, enc.len() - 1] {
            assert!(Filter::LogTemplate.undo(&enc[..cut]).is_err());
        }
        let mut extra = enc.clone();
        extra.extend_from_slice(b"x\n");
        assert!(Filter::LogTemplate.undo(&extra).is_err());
    }
}
