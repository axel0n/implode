use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use implode_core::parallel::{self, CompressOptions};
use implode_core::Mode;

pub fn run(count: usize, interactive: bool) -> Result<()> {
    let root = std::env::temp_dir().join(format!("implode-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root)?;
    let files = generate(&root, count)?;
    let tools = discover_tools(&root);
    let mut implode_total = 0u64;
    let mut zstd_total = 0u64;
    let mut rar_total = 0u64;
    let mut implode_ms = 0u128;
    let mut zstd_ms = 0u128;
    let mut rar_ms = 0u128;
    let mut wins = 0usize;
    let mut rar_wins = 0usize;
    let mut rar_cases = 0usize;

    if interactive {
        println!("IMPLODE // BENCHMRK");
        println!("{count} deterministic files on this PC\n");
    }
    for (index, file) in files.iter().enumerate() {
        let data = std::fs::read(file)?;
        let started = Instant::now();
        let mut options = CompressOptions::new(Mode::Neutron, 4);
        options.verify = false;
        let (archive, _) = parallel::compress(&data, &options)?;
        let implode_time = started.elapsed();
        implode_total += archive.len() as u64;
        implode_ms += implode_time.as_millis();

        let zstd = if let Some(tool) = tools.zstd.as_ref() {
            let target = root.join(format!("case-{index}.zst"));
            let started = Instant::now();
            let status = Command::new(tool)
                .args(["-19", "-q", "-f", "-o"])
                .arg(&target)
                .arg(file)
                .status();
            let elapsed = started.elapsed();
            let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            let _ = std::fs::remove_file(&target);
            if status.map(|s| s.success()).unwrap_or(false) {
                zstd_total += size;
                zstd_ms += elapsed.as_millis();
                Some(size)
            } else {
                None
            }
        } else {
            None
        };

        let rar = if let Some(tool) = tools.rar.as_ref() {
            let target = root.join(format!("case-{index}.rar"));
            let started = Instant::now();
            let status = Command::new(tool)
                .args(["a", "-idq", "-m5", "-ep1"])
                .arg(&target)
                .arg(file)
                .status();
            let elapsed = started.elapsed();
            let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
            let _ = std::fs::remove_file(&target);
            if status.map(|s| s.success()).unwrap_or(false) {
                rar_cases += 1;
                rar_total += size;
                rar_ms += elapsed.as_millis();
                Some(size)
            } else {
                None
            }
        } else {
            None
        };

        if zstd.map(|size| archive.len() as u64 <= size).unwrap_or(true) {
            wins += 1;
        }
        if rar.map(|size| archive.len() as u64 <= size).unwrap_or(false) {
            rar_wins += 1;
        }

        if interactive && (index + 1) % 10 == 0 {
            println!(
                "  {:>3}/{}  implode {:>8} B  zstd {:>8} B  rar {:>8} B",
                index + 1,
                files.len(),
                implode_total,
                if tools.zstd.is_some() { zstd_total.to_string() } else { "-".into() },
                if tools.rar.is_some() { rar_total.to_string() } else { "-".into() },
            );
        }
    }

    println!("\nRESULT");
    println!("  Implode  {:>10} B  {:>8.2}s  wins {wins}/{}", implode_total, implode_ms as f64 / 1000.0, files.len());
    if tools.zstd.is_some() {
        println!("  zstd -19 {:>10} B  {:>8.2}s  wins {}/{}", zstd_total, zstd_ms as f64 / 1000.0, files.len() - wins, files.len());
    } else {
        println!("  zstd     not found");
    }
    if tools.rar.is_some() {
        println!(
            "  WinRAR   {:>10} B  {:>8.2}s  wins {}/{}",
            rar_total,
            rar_ms as f64 / 1000.0,
            rar_cases.saturating_sub(rar_wins),
            rar_cases
        );
    } else {
        println!("  WinRAR   not found");
    }
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

struct Tools {
    zstd: Option<PathBuf>,
    rar: Option<PathBuf>,
}

fn discover_tools(_root: &Path) -> Tools {
    let zstd = implode_core::bench::Tools::discover(&std::env::current_dir().unwrap_or_default())
        .zstd;
    let rar = [
        PathBuf::from(r"C:\Program Files\WinRAR\Rar.exe"),
        PathBuf::from(r"C:\Program Files (x86)\WinRAR\Rar.exe"),
    ]
    .into_iter()
    .find(|path| path.is_file())
    .or_else(|| {
        Command::new("rar")
            .arg("-?")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|_| PathBuf::from("rar"))
    });
    Tools { zstd, rar }
}

fn generate(root: &Path, count: usize) -> Result<Vec<PathBuf>> {
    let mut files = Vec::with_capacity(count);
    let mut state = 0x1234_5678_9abc_def0u64;
    for index in 0..count {
        let size = 8_192 + (index % 13) * 3_071;
        let mut data = Vec::with_capacity(size);
        match index % 10 {
            0 | 1 | 2 => {
                let mut line = 0usize;
                while data.len() < size {
                    data.extend_from_slice(
                        format!(
                            "2026-11-02T12:{:02}:{:02}Z INFO worker={} request={} status=ok latency={}ms\n",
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
