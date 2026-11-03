use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use implode_core::parallel::{self, CompressOptions};
use implode_core::Mode;

#[derive(Clone, Copy)]
enum Entry {
    Implode(Mode),
    Zstd(u8),
    Rar,
}

impl Entry {
    fn label(self) -> String {
        match self {
            Entry::Implode(mode) => format!("Implode {}", mode.as_str()),
            Entry::Zstd(level) => format!("zstd -{level}"),
            Entry::Rar => "WinRAR -m5".into(),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Total {
    bytes: u64,
    micros: u128,
    ok: bool,
}

pub fn run(count: usize, interactive: bool, modes: &[Mode]) -> Result<()> {
    let root = std::env::temp_dir().join(format!("implode-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let files = generate(&root, count)?;
    let tools = discover_tools(&root);

    let mut entries = Vec::new();
    for &mode in modes {
        entries.push(Entry::Implode(mode));
    }
    // Three reference points, not a single cherry-picked zstd level. zstd and
    // WinRAR times include process startup and file output; Implode is called
    // in-process. The table says what each point costs.
    for level in [9u8, 15, 19] {
        if tools.zstd.is_some() {
            entries.push(Entry::Zstd(level));
        }
    }
    if tools.rar.is_some() {
        entries.push(Entry::Rar);
    }
    let mut totals = vec![Total::default(); entries.len()];
    let mut input_total = 0u64;

    if interactive {
        println!("IMPLODE // BENCHMRK");
        println!("{count} deterministic mixed-size files on this PC");
        println!(
            "implode: {}\n",
            modes.iter().map(|mode| mode.as_str()).collect::<Vec<_>>().join(", ")
        );
    }

    for (index, file) in files.iter().enumerate() {
        let data = std::fs::read(file)?;
        input_total += data.len() as u64;

        for (slot, entry) in entries.iter().copied().enumerate() {
            let started = Instant::now();
            let result = match entry {
                Entry::Implode(mode) => {
                    let level = match mode {
                        Mode::Fast => 0,
                        Mode::Balanced => 2,
                        Mode::Neutron => 4,
                        Mode::Hadron => 2,
                        _ => 0,
                    };
                    let mut options = CompressOptions::new(mode, level);
                    options.verify = false;
                    parallel::compress(&data, &options).map(|(archive, _)| archive.len() as u64)
                }
                Entry::Zstd(level) => {
                    let target = root.join(format!("case-{index:03}-z{level}.zst"));
                    let _ = std::fs::remove_file(&target);
                    let status = Command::new(tools.zstd.as_ref().expect("zstd checked above"))
                        .arg(format!("-{level}"))
                        .args(["-T0", "-q", "-f", "-o"])
                        .arg(&target)
                        .arg(file)
                        .status();
                    let size = std::fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
                    let _ = std::fs::remove_file(&target);
                    if status.map(|status| status.success()).unwrap_or(false) {
                        Ok(size)
                    } else {
                        anyhow::bail!("zstd failed on {}", file.display())
                    }
                }
                Entry::Rar => {
                    let target = root.join(format!("case-{index:03}.rar"));
                    let _ = std::fs::remove_file(&target);
                    let status = Command::new(tools.rar.as_ref().expect("rar checked above"))
                        .args(["a", "-idq", "-m5", "-ep1"])
                        .arg(&target)
                        .arg(file)
                        .status();
                    let size = std::fs::metadata(&target).map(|meta| meta.len()).unwrap_or(0);
                    let _ = std::fs::remove_file(&target);
                    if status.map(|status| status.success()).unwrap_or(false) {
                        Ok(size)
                    } else {
                        anyhow::bail!("WinRAR failed on {}", file.display())
                    }
                }
            };
            let elapsed = started.elapsed();
            if let Ok(bytes) = result {
                totals[slot].bytes += bytes;
                totals[slot].micros += elapsed.as_micros();
                totals[slot].ok = true;
            }
        }

        if interactive && (index + 1) % 10 == 0 {
            println!("  {:>3}/{}", index + 1, files.len());
        }
    }

    // Pareto frontier: a point is useful unless another point is both smaller
    // and faster. This avoids declaring one fixed zstd level the "winner".
    let dominated: Vec<bool> = (0..entries.len())
        .map(|i| {
            (0..entries.len()).any(|j| {
                i != j
                    && totals[j].ok
                    && totals[i].ok
                    && totals[j].micros <= totals[i].micros
                    && totals[j].bytes <= totals[i].bytes
                    && (totals[j].micros < totals[i].micros || totals[j].bytes < totals[i].bytes)
            })
        })
        .collect();

    println!("\nRESULT");
    println!("  input {:>12} B", input_total);
    println!(
        "  {:<18} {:>12} {:>10} {:>8}",
        "configuration", "bytes", "time", "ratio"
    );
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|&index| totals[index].micros);
    for index in order {
        let total = totals[index];
        let ratio = if input_total == 0 {
            0.0
        } else {
            total.bytes as f64 / input_total as f64 * 100.0
        };
        println!(
            "{:<20} {:>12} B {:>8.2}s {:>7.1}% {}",
            entries[index].label(),
            total.bytes,
            total.micros as f64 / 1_000_000.0,
            ratio,
            if dominated[index] { "" } else { "*" }
        );
    }
    println!("\n  * = not dominated on both size and time");
    println!("  Implode -j0 in-process; zstd -T0 and WinRAR include process startup.");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

struct Tools {
    zstd: Option<PathBuf>,
    rar: Option<PathBuf>,
}

fn discover_tools(_root: &Path) -> Tools {
    Tools {
        zstd: crate::tools::discover_zstd(),
        rar: crate::tools::discover_rar(),
    }
}

fn generate(root: &Path, count: usize) -> Result<Vec<PathBuf>> {
    let mut files = Vec::with_capacity(count);
    let mut state = 0x1234_5678_9abc_def0u64;
    for index in 0..count {
        // Mixed sizes: small enough to keep the suite quick, large enough that
        // per-file setup is not the whole measurement.
        let size = match index % 6 {
            0 => 16 * 1024,
            1 => 32 * 1024,
            2 => 64 * 1024,
            3 => 128 * 1024,
            4 => 256 * 1024,
            _ => 512 * 1024,
        };
        let mut data = Vec::with_capacity(size);
        match index % 10 {
            0 | 1 | 2 => {
                let mut line = 0usize;
                while data.len() < size {
                    data.extend_from_slice(
                        format!(
                            "2026-11-03T12:{:02}:{:02}Z INFO worker={} request={} status=ok latency={}ms\n",
                            line % 60,
                            line % 60,
                            index % 8,
                            line,
                            (line * 17 + index) % 400
                        )
                        .as_bytes(),
                    );
                    line += 1;
                }
            }
            3 | 4 => {
                let mut id = 0usize;
                while data.len() < size {
                    data.extend_from_slice(
                        format!(
                            "{{\"id\":{id},\"kind\":\"item-{index}\",\"value\":{},\"tags\":[\"alpha\",\"beta\",\"gamma\"],\"ok\":true}}\n",
                            (id * 31 + index) % 10_000
                        )
                        .as_bytes(),
                    );
                    id += 1;
                }
            }
            5 => {
                let mut row = 0usize;
                while data.len() < size {
                    data.extend_from_slice(
                        format!("{row},{},{},{},zone-{}\n", row * 3, row * 7, (row * 13) % 997, index % 6)
                            .as_bytes(),
                    );
                    row += 1;
                }
            }
            6 => data.resize(size, 0),
            7 => {
                while data.len() < size {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    data.extend_from_slice(&state.to_le_bytes());
                }
            }
            8 => {
                let block = b"implode/implode/implode/0123456789/archive/archive/archive\n";
                while data.len() < size {
                    data.extend_from_slice(block);
                }
            }
            _ => {
                let mut value = 0u32;
                while data.len() < size {
                    value = value.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    data.extend_from_slice(&value.to_le_bytes());
                    data.extend_from_slice(b"mesh,");
                }
            }
        }
        data.truncate(size);
        let path = root.join(format!("case-{index:03}.bin"));
        std::fs::write(&path, data).with_context(|| format!("write {}", path.display()))?;
        files.push(path);
    }
    Ok(files)
}
