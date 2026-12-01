use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::execute;
use crossterm::queue;
use crossterm::style::{Color, Print, ResetColor, SetForegroundColor};
use crossterm::terminal::{self, Clear, ClearType};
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

/// Animated live table shown when stdout is a real terminal.
struct BenchUi {
    stdout: io::Stdout,
    width: usize,
}

impl BenchUi {
    fn new() -> Result<Option<BenchUi>> {
        let stdout = io::stdout();
        if !stdout.is_terminal() {
            return Ok(None);
        }
        let mut stdout = stdout;
        execute!(stdout, Hide, MoveTo(0, 0), Clear(ClearType::All))?;
        let width = usize::from(terminal::size().unwrap_or((100, 30)).0);
        Ok(Some(BenchUi { stdout, width }))
    }

    fn draw(
        &mut self,
        case: usize,
        total_cases: usize,
        current: &str,
        entries: &[Entry],
        totals: &[Total],
        input_total: u64,
        case_winners: &[u8],
        tick: usize,
    ) -> Result<()> {
        self.width = usize::from(terminal::size().unwrap_or((100, 30)).0).max(48);
        let width = self.width;
        let max_time = totals
            .iter()
            .filter(|t| t.ok)
            .map(|t| t.micros)
            .max()
            .unwrap_or(1);
        let max_size = totals
            .iter()
            .filter(|t| t.ok)
            .map(|t| t.bytes)
            .max()
            .unwrap_or(1);
        let bars_width = width.saturating_sub(52).max(16);
        let size_bar = (bars_width / 2).max(8);
        let time_bar = (bars_width - size_bar).max(8);
        let mut row = 0usize;

        line_clear(&mut self.stdout, row)?;
        queue!(
            self.stdout,
            SetForegroundColor(Color::Rgb {
                r: 96,
                g: 165,
                b: 250
            }),
            Print(" IMPLODE // BENCHMRK"),
            ResetColor,
            SetForegroundColor(Color::DarkGrey),
            Print(format!(
                "  {} {:>3}/{:<3}   input {}",
                spinner(tick),
                case,
                total_cases,
                human(input_total)
            )),
            ResetColor
        )?;
        row += 1;

        line_clear(&mut self.stdout, row)?;
        queue!(self.stdout, Print(" "))?;
        let progress_width = width.saturating_sub(12).max(10);
        let filled = (case as f64 / total_cases.max(1) as f64 * progress_width as f64) as usize;
        for index in 0..progress_width {
            let color = if index < filled {
                Color::Rgb {
                    r: 46,
                    g: 196,
                    b: 182,
                }
            } else {
                Color::Rgb {
                    r: 48,
                    g: 54,
                    b: 68,
                }
            };
            queue!(
                self.stdout,
                SetForegroundColor(color),
                Print(if index < filled { "█" } else { "░" })
            )?;
        }
        queue!(
            self.stdout,
            ResetColor,
            Print(format!(
                " {:>5.1}%",
                case as f64 / total_cases.max(1) as f64 * 100.0
            ))
        )?;
        row += 1;

        line_clear(&mut self.stdout, row)?;
        queue!(
            self.stdout,
            SetForegroundColor(Color::DarkGrey),
            Print(" case  "),
            SetForegroundColor(Color::Rgb {
                r: 230,
                g: 232,
                b: 238
            }),
            Print(clip(current, width.saturating_sub(8))),
            ResetColor
        )?;
        row += 1;
        row += 1;

        line_clear(&mut self.stdout, row)?;
        queue!(
            self.stdout,
            SetForegroundColor(Color::DarkGrey),
            Print(" configuration       size               time"),
            ResetColor
        )?;
        row += 1;

        for (index, entry) in entries.iter().enumerate() {
            let total = totals[index];
            let ratio = if input_total == 0 {
                0.0
            } else {
                total.bytes as f64 / input_total as f64
            };
            let size_fill = if max_size == 0 {
                0
            } else {
                (total.bytes as f64 / max_size as f64 * size_bar as f64) as usize
            };
            let time_fill = if max_time == 0 {
                0
            } else {
                (total.micros as f64 / max_time as f64 * time_bar as f64) as usize
            };
            let color = entry_color(*entry);
            line_clear(&mut self.stdout, row)?;
            queue!(
                self.stdout,
                SetForegroundColor(color),
                Print(format!(" {:<18}", entry.label())),
                SetForegroundColor(Color::DarkGrey),
                Print(" size ")
            )?;
            let size_color = if total.ok { color } else { Color::DarkGrey };
            for cell in 0..size_bar {
                queue!(
                    self.stdout,
                    SetForegroundColor(if cell < size_fill {
                        size_color
                    } else {
                        Color::Rgb {
                            r: 48,
                            g: 54,
                            b: 68,
                        }
                    }),
                    Print(if cell < size_fill { "█" } else { "░" })
                )?;
            }
            queue!(
                self.stdout,
                SetForegroundColor(Color::DarkGrey),
                Print(format!(" {:>5.1}%  time ", ratio * 100.0))
            )?;
            for cell in 0..time_bar {
                queue!(
                    self.stdout,
                    SetForegroundColor(if cell < time_fill {
                        color
                    } else {
                        Color::Rgb {
                            r: 48,
                            g: 54,
                            b: 68,
                        }
                    }),
                    Print(if cell < time_fill { "█" } else { "░" })
                )?;
            }
            queue!(
                self.stdout,
                ResetColor,
                Print(format!(" {:>6.2}s", total.micros as f64 / 1_000_000.0))
            )?;
            row += 1;
        }

        row += 1;
        line_clear(&mut self.stdout, row)?;
        queue!(
            self.stdout,
            SetForegroundColor(Color::DarkGrey),
            Print(" case winners  "),
            ResetColor
        )?;
        let start = case_winners.len().saturating_sub(width.saturating_sub(18));
        for &winner in &case_winners[start..] {
            let color = entries
                .get(winner as usize)
                .copied()
                .map(entry_color)
                .unwrap_or(Color::DarkGrey);
            queue!(self.stdout, SetForegroundColor(color), Print("█"))?;
        }
        for _ in
            case_winners.len().saturating_sub(width.saturating_sub(18))..width.saturating_sub(18)
        {
            queue!(
                self.stdout,
                SetForegroundColor(Color::Rgb {
                    r: 48,
                    g: 54,
                    b: 68
                }),
                Print("░")
            )?;
        }
        row += 1;
        line_clear(&mut self.stdout, row)?;
        queue!(
            self.stdout,
            SetForegroundColor(Color::DarkGrey),
            Print(" live · shorter size/time bars are better · 22 cases"),
            ResetColor
        )?;
        self.stdout.flush()?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        execute!(
            self.stdout,
            Show,
            ResetColor,
            MoveTo(0, 0),
            Clear(ClearType::All)
        )?;
        self.stdout.flush()?;
        Ok(())
    }
}

fn line_clear(stdout: &mut io::Stdout, row: usize) -> Result<()> {
    queue!(stdout, MoveTo(0, row as u16), Clear(ClearType::CurrentLine))?;
    Ok(())
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn spinner(tick: usize) -> &'static str {
    const FRAMES: [&str; 4] = ["◐", "◓", "◑", "◒"];
    FRAMES[tick % FRAMES.len()]
}

fn human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

fn entry_color(entry: Entry) -> Color {
    match entry {
        Entry::Implode(_) => Color::Rgb {
            r: 96,
            g: 165,
            b: 250,
        },
        Entry::Zstd(_) => Color::Rgb {
            r: 255,
            g: 209,
            b: 102,
        },
        Entry::Rar => Color::Rgb {
            r: 255,
            g: 140,
            b: 90,
        },
    }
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
    let mut case_winners = Vec::with_capacity(files.len());
    let mut tick = 0usize;
    let mut ui = if interactive { BenchUi::new()? } else { None };

    if interactive && ui.is_none() {
        println!("IMPLODE // BENCHMRK");
        println!("{count} deterministic mixed-size files on this PC");
        println!(
            "implode: {}\n",
            modes
                .iter()
                .map(|mode| mode.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    for (index, file) in files.iter().enumerate() {
        let data = std::fs::read(file)?;
        input_total += data.len() as u64;
        let mut case_sizes = Vec::with_capacity(entries.len());

        for (slot, entry) in entries.iter().copied().enumerate() {
            let started = Instant::now();
            let result = match entry {
                Entry::Implode(mode) => {
                    let level = match mode {
                        Mode::Fast => 0,
                        Mode::Balanced => 2,
                        Mode::Neutron => 2,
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
                    let size = std::fs::metadata(&target)
                        .map(|meta| meta.len())
                        .unwrap_or(0);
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
                    let size = std::fs::metadata(&target)
                        .map(|meta| meta.len())
                        .unwrap_or(0);
                    let _ = std::fs::remove_file(&target);
                    if status.map(|status| status.success()).unwrap_or(false) {
                        Ok(size)
                    } else {
                        anyhow::bail!("WinRAR failed on {}", file.display())
                    }
                }
            };
            let elapsed = started.elapsed();
            let bytes = result?;
            totals[slot].bytes += bytes;
            totals[slot].micros += elapsed.as_micros();
            totals[slot].ok = true;
            case_sizes.push(bytes);
        }

        let winner = case_sizes
            .iter()
            .enumerate()
            .min_by_key(|(_, bytes)| *bytes)
            .map(|(index, _)| index as u8)
            .unwrap_or(0);
        case_winners.push(winner);

        if let Some(ui) = ui.as_mut() {
            ui.draw(
                index + 1,
                files.len(),
                &file.display().to_string(),
                &entries,
                &totals,
                input_total,
                &case_winners,
                tick,
            )?;
            tick += 1;
        } else if interactive && (index + 1) % 10 == 0 {
            println!("  {:>3}/{}", index + 1, files.len());
        }
    }
    if let Some(ui) = ui {
        ui.finish()?;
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
                        format!(
                            "{row},{},{},{},zone-{}\n",
                            row * 3,
                            row * 7,
                            (row * 13) % 997,
                            index % 6
                        )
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
