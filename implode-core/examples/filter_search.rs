//! Filter brute-force search: for each chunk, compress with every
//! candidate filter config and report payload bytes vs the chooser's pick.
//!
//! Drives the public `compress_chunk_with` per filter, the public
//! `ContentPipeline::prefilter` candidate, and the public `trial_filter`
//! verdict (what production actually uses), with `decode_chunk`
//! round-trip checks on every config. Encoder-only measurement; the wire is
//! untouched (every config tested is a legal chunk the decoder reads).
//!
//! Usage:
//!   cargo run --release --example filter_search -- <file>... [--mode fast] [--level 0]
//!
//! Output CSV (stdout): file,chunk,chunk_bytes,config,payload_bytes,chooser,best
//! where chooser=1 marks the trial-gate verdict and best=1 marks a grid minimum
//! (ties keep every minimum marked; the gap analysis uses min bytes).

use implode_core::dict::Dictionary;
use implode_core::filters::{transpose_filter, Filter};
use implode_core::parallel::{plan_chunks, trial_filter};
use implode_core::pipeline::generic::{decode_chunk, GenericTextBinaryPipeline};
use implode_core::pipeline::{AudioPipeline, ContentPipeline};
use implode_core::routing;
use implode_core::{ContentType, Mode};

fn label(f: &Filter) -> String {
    match f {
        Filter::None => "none".to_string(),
        Filter::Delta(d) => format!("delta-{d}"),
        Filter::Numbers(w) => format!("numbers-{w}"),
        Filter::Transpose {
            width,
            stride,
            head,
            ..
        } => {
            format!("transpose-{width}-{stride}-{head}")
        }
        Filter::EvenOdd => "even-odd".to_string(),
        Filter::Deint(inner) => format!("deint-{}", label(inner)),
        Filter::CsvTranspose { rows, cols, .. } => format!("csv-{rows}-{cols}"),
        Filter::X86Bcj => "x86-bcj".to_string(),
        Filter::X86Ex { flags, bits, .. } => format!("x86ex-{flags}-{bits}"),
        Filter::PrefixTranspose { width, rows, .. } => format!("prefix-{width}-{rows}"),
        Filter::PrefixSplit { width, rows, .. } => format!("split-{width}-{rows}"),
        Filter::IndentStrip { rows, .. } => format!("indent-{rows}"),
        Filter::RecordTranspose {
            record_size, rows, ..
        } => format!("record-{record_size}-{rows}"),
        Filter::WordToken => "word-token".to_string(),
        Filter::WordDict(words) => format!("word-dict-{}", words.len()),
        Filter::NumDelta(_, inner) => format!("num-delta-{}", label(inner)),
        Filter::TsDelta(_, inner) => format!("ts-delta-{}", label(inner)),
        Filter::LogTemplate => "log-template".to_string(),
    }
}

fn parse_mode(s: &str) -> Mode {
    match s {
        "fast" => Mode::Fast,
        "balanced" => Mode::Balanced,
        "neutron" => Mode::Neutron,
        _ => panic!("want fast|balanced|neutron"),
    }
}

fn main() {
    let mut files: Vec<String> = Vec::new();
    let mut mode = Mode::Fast;
    let mut level = 0u8;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mode" => mode = parse_mode(&args.next().expect("--mode needs a value")),
            "--level" => {
                level = args
                    .next()
                    .expect("--level needs a value")
                    .parse()
                    .expect("level")
            }
            f => files.push(f.to_string()),
        }
    }
    assert!(
        !files.is_empty(),
        "usage: filter_search <file>... [--mode fast] [--level 0]"
    );

    println!("file,chunk,chunk_bytes,config,payload_bytes,chooser,best");
    for f in &files {
        let data = std::fs::read(f).expect("read input");
        let route = routing::route(f, &data);
        // Mirror parallel.rs prefilter_of: audio pipeline for audio, generic else.
        let generic = GenericTextBinaryPipeline::new(level);
        let audio = AudioPipeline::new(level);
        let chooser: &dyn ContentPipeline = if route.content == ContentType::Audio {
            &audio
        } else {
            &generic
        };
        let engine = GenericTextBinaryPipeline::new(level);
        let dict = Dictionary::default();
        let total = data.len();
        let chunks = plan_chunks(total, mode, 1);
        for (ci, c) in chunks.iter().enumerate() {
            let slice = &data[c.offset..c.offset + c.len];
            let candidates = chooser.prefilter_candidates(slice);
            let picked = candidates.first().cloned().unwrap_or(Filter::None);
            // Production behavior: the trial gate may demote the pick to none.
            let decided = trial_filter(&engine, slice, &dict, mode, level, total, candidates)
                .expect("trial_filter");
            let picked_label = label(&decided);
            // Candidate grid: chooser's pick + every tunable family.
            let mut grid: Vec<Filter> = vec![
                Filter::None,
                Filter::EvenOdd,
                Filter::X86Bcj,
                picked.clone(),
            ];
            for d in [1u32, 2, 4, 8, 16] {
                grid.push(Filter::Delta(d));
            }
            for w in [2u32, 4, 8, 16, 32] {
                grid.push(Filter::Numbers(w));
            }
            for w in [4u32, 8, 16, 32] {
                if let Some(t) = transpose_filter(slice, w) {
                    grid.push(t);
                }
            }
            // Deduplicate by label (transpose configs carry Arcs; labels compare).
            let mut seen = std::collections::HashSet::new();
            let mut results: Vec<(String, usize)> = Vec::new();
            for g in &grid {
                let lb = label(g);
                if !seen.insert(lb.clone()) {
                    continue;
                }
                let r = engine
                    .compress_chunk_with(slice, &dict, mode, total, g.clone())
                    .expect("compress_chunk_with");
                // Every tested config must decode back to the slice. A filter
                // that cannot round-trip its own chunk is reported as 0 bytes
                // so the search still finishes and names the culprit.
                match decode_chunk(&r.payload, &dict) {
                    Ok((back, _)) if back == slice => {
                        results.push((lb, r.payload.len()));
                    }
                    other => {
                        let why = match other {
                            Ok(_) => "mismatch".to_string(),
                            Err(e) => format!("{e}"),
                        };
                        eprintln!("filter {lb} roundtrip failed: {why}");
                        results.push((lb, 0));
                    }
                }
            }
            let min = results.iter().map(|(_, n)| *n).min().unwrap();
            for (lb, n) in &results {
                println!(
                    "{},{},{},{},{},{},{}",
                    f,
                    ci,
                    slice.len(),
                    lb,
                    n,
                    (*lb == picked_label) as u8,
                    (*n == min) as u8
                );
            }
        }
    }
}
