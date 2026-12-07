use implode_core::difftest::{check_buffer, check_stream, synthetic, Pattern};
use implode_core::Mode;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const SIZES: [usize; 6] = [1024, 100_000, 1 << 20, 3_900_000, 4_300_000, 8 << 20];
const MAX_FREE_BYTES: usize = 1 << 20;

struct Input {
    name: String,
    data: Vec<u8>,
    text_synth: bool,
}

fn plans(len: usize, text_synth: bool, max_all: bool) -> Vec<(Mode, u8, usize)> {
    let mut v = Vec::new();
    for mode in [Mode::Fast, Mode::Balanced] {
        for threads in [1usize, 4, 0] {
            v.push((mode, 0, threads));
        }
    }
    if max_all || len <= MAX_FREE_BYTES {
        for threads in [1usize, 4, 0] {
            v.push((Mode::Neutron, 2, threads));
        }
    } else if text_synth && len >= (4 << 20) {
        v.push((Mode::Neutron, 2, 1));
    }
    v
}

fn stream_cell(input: &Input, mode: Mode, threads: usize) -> bool {
    input.name.starts_with("synth-")
        && matches!(mode, Mode::Fast | Mode::Balanced)
        && matches!(input.data.len(), 1024 | 1048576 | 4300000)
        && matches!(threads, 1 | 4 | 0)
}

fn corpus_inputs(tier: &str, out: &mut Vec<Input>) -> std::io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("bench/corpus-pinned/slices");
    let tiers: &[&str] = match tier {
        "t0" => &["t0"],
        "t1" => &["t0", "t1"],
        _ => &[],
    };
    for t in tiers {
        let dir = root.join(t);
        let mut names: Vec<String> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "MANIFEST")
            .collect();
        names.sort();
        for n in names {
            let data = fs::read(dir.join(&n))?;
            out.push(Input {
                name: format!("{t}/{n}"),
                data,
                text_synth: false,
            });
        }
    }
    Ok(())
}

fn json_escape(s: &str) -> String {
    s.replace('\\', "/").replace('"', "'")
}

fn main() -> std::io::Result<()> {
    let mut preset = "t1".to_string();
    let mut json: Option<PathBuf> = None;
    let mut stream = true;
    let mut max_all = false;
    let mut extra: Vec<PathBuf> = Vec::new();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--preset" => {
                i += 1;
                preset = args.get(i).cloned().unwrap_or_else(|| "t1".into());
            }
            "--json" => {
                i += 1;
                json = args.get(i).map(PathBuf::from);
            }
            "--no-stream" => stream = false,
            "--max-all" => max_all = true,
            "--files" => {
                i += 1;
                if let Some(list) = args.get(i) {
                    extra.extend(list.split(',').map(PathBuf::from));
                }
            }
            "-h" | "--help" => {
                println!(
                    "usage: diff_sweep [--preset t0|t1|synth] [--files a,b] \
                     [--json out.jsonl] [--no-stream] [--max-all]"
                );
                return Ok(());
            }
            other => extra.push(PathBuf::from(other)),
        }
        i += 1;
    }

    let mut inputs: Vec<Input> = Vec::new();
    for p in &extra {
        let data = fs::read(p)?;
        inputs.push(Input {
            name: p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            data,
            text_synth: false,
        });
    }
    if extra.is_empty() {
        corpus_inputs(&preset, &mut inputs)?;
        for pattern in Pattern::ALL {
            for len in SIZES {
                inputs.push(Input {
                    name: format!("synth-{}-{len}", pattern.name()),
                    data: synthetic(pattern, len),
                    text_synth: pattern == Pattern::Text,
                });
            }
        }
    }

    let mut out = match &json {
        Some(p) => Some(BufWriter::new(File::create(p)?)),
        None => None,
    };

    let started = Instant::now();
    let (mut cells, mut failed, mut bytes_in) = (0u64, 0u64, 0u64);
    for input in &inputs {
        for (mode, level, threads) in plans(input.data.len(), input.text_synth, max_all) {
            for api in ["buffer", "stream"] {
                if api == "stream" && (!stream || !stream_cell(input, mode, threads)) {
                    continue;
                }
                let t = Instant::now();
                let res = if api == "stream" {
                    check_stream(&input.data, mode, level, threads)
                } else {
                    check_buffer(&input.data, mode, level, threads)
                };
                let ms = t.elapsed().as_millis() as u64;
                cells += 1;
                bytes_in += input.data.len() as u64;
                let (ok, container, chunks, err) = match &res {
                    Ok(c) => (true, c.container, c.chunks, String::new()),
                    Err(e) => {
                        failed += 1;
                        (false, 0, 0, e.to_string())
                    }
                };
                println!(
                    "{:<38} {:<8} L{} j{:<2} {:<6} {:>10} -> {:>10}  {} chunk(s) {:>5} ms{}",
                    input.name,
                    format!("{mode:?}"),
                    level,
                    threads,
                    api,
                    input.data.len(),
                    container,
                    chunks,
                    ms,
                    if ok { "" } else { "  <-- FAILED" }
                );
                if !ok {
                    println!("    {err}");
                }
                if let Some(w) = out.as_mut() {
                    writeln!(
                        w,
                        "{{\"input\":\"{}\",\"mode\":\"{:?}\",\"level\":{},\"threads\":{},\
                         \"api\":\"{}\",\"in\":{},\"out\":{},\"chunks\":{},\"ms\":{},\
                         \"ok\":{},\"err\":\"{}\"}}",
                        json_escape(&input.name),
                        mode,
                        level,
                        threads,
                        api,
                        input.data.len(),
                        container,
                        chunks,
                        ms,
                        ok,
                        json_escape(&err)
                    )?;
                }
            }
        }
    }
    if let Some(mut w) = out {
        writeln!(
            w,
            "{{\"summary\":true,\"cells\":{cells},\"failed\":{failed},\
             \"bytes\":{bytes_in},\"seconds\":{:.1}}}",
            started.elapsed().as_secs_f64()
        )?;
    }
    println!(
        "\n{cells} cells, {} bytes encoded, {:.1} s, {failed} failed",
        bytes_in,
        started.elapsed().as_secs_f64()
    );
    if failed > 0 {
        std::process::exit(1);
    }
    Ok(())
}
