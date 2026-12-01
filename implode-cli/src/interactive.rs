use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::execute;
use crossterm::queue;
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{self, Clear, ClearType};
use implode_core::parallel::{self, CompressOptions};
use implode_core::progress::ChunkProgress;
use implode_core::Mode;

use crate::bundle;

const LOGO: &str = include_str!("../assets/implode-logo.ans");

#[derive(Clone, Copy, Default)]
struct Snapshot {
    bytes_in: u64,
    bytes_out: u64,
    chunks_done: u64,
    chunks_total: u64,
}

pub fn run() -> Result<()> {
    let mut stdout = io::stdout();
    if !stdout.is_terminal() {
        println!("implode: interactive mode needs a terminal; use `implode compress <file>`");
        return Ok(());
    }
    clear_screen(&mut stdout)?;
    execute!(
        stdout,
        SetForegroundColor(Color::Rgb {
            r: 96,
            g: 165,
            b: 250
        }),
        SetAttribute(Attribute::Bold),
        Print(LOGO),
        ResetColor,
        SetAttribute(Attribute::Reset),
        Print("\r\n"),
        SetForegroundColor(Color::Rgb {
            r: 230,
            g: 232,
            b: 238
        }),
        Print("axel0n · Paul, the developer of Implode\r\n\r\n"),
        ResetColor,
        SetForegroundColor(Color::DarkGrey),
        Print("Type `help` for commands. `cmprs <file>` starts compressing.\r\n\r\n"),
        ResetColor
    )?;
    stdout.flush()?;

    let stdin = io::stdin();
    loop {
        execute!(
            stdout,
            SetForegroundColor(Color::Rgb {
                r: 96,
                g: 165,
                b: 250
            }),
            Print("implode ▸ "),
            ResetColor
        )?;
        stdout.flush()?;
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match dispatch(line) {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => {
                execute!(
                    stdout,
                    SetForegroundColor(Color::Rgb {
                        r: 255,
                        g: 100,
                        b: 100
                    }),
                    Print(format!("error: {error}\r\n")),
                    ResetColor
                )?;
            }
        }
    }
    Ok(())
}

fn dispatch(line: &str) -> Result<bool> {
    let mut parts = shell_words(line);
    if parts.is_empty() {
        return Ok(false);
    }
    let command = parts.remove(0).to_ascii_lowercase();
    match command.as_str() {
        "exit" | "quit" | "q" => return Ok(true),
        "help" | "?" => {
            print_help();
            return Ok(false);
        }
        "clear" | "cls" => {
            clear_screen(&mut io::stdout())?;
            return Ok(false);
        }
        "cmprs" | "compress" => {
            let mut mode = Mode::Neutron;
            let mut mode_explicit = false;
            let mut paths = Vec::new();
            for part in parts {
                match part.as_str() {
                    "--fast" => {
                        mode = Mode::Fast;
                        mode_explicit = true;
                    }
                    "--balanced" => {
                        mode = Mode::Balanced;
                        mode_explicit = true;
                    }
                    "--neutron" => {
                        mode = Mode::Neutron;
                        mode_explicit = true;
                    }
                    "--hadron" => {
                        mode = Mode::Hadron;
                        mode_explicit = true;
                    }
                    "--byteplane" | "--planes" => {
                        mode = Mode::BytePlane4;
                        mode_explicit = true;
                    }
                    _ if part.starts_with('-') => {}
                    _ => paths.push(PathBuf::from(part)),
                }
            }
            if paths.is_empty() {
                anyhow::bail!("cmprs needs at least one file or folder");
            }
            compress_interactive(&paths, mode, !mode_explicit)?;
            return Ok(false);
        }
        "dc" | "decompress" => {
            if parts.is_empty() {
                anyhow::bail!("dc needs a .vdx file");
            }
            let force = parts.iter().any(|part| part == "--force");
            let positional: Vec<&String> = parts
                .iter()
                .filter(|part| part.as_str() != "--force")
                .collect();
            let input = PathBuf::from(positional[0]);
            let destination = positional
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| crate::default_extract_destination(&input));
            let written = crate::explorer::extract_to(&input, &destination, force)?;
            println!(
                "restored {} item(s) to {}",
                written.len(),
                destination.display()
            );
            return Ok(false);
        }
        "open" | "ls" => {
            let path = parts
                .first()
                .map(PathBuf::from)
                .context("open needs a .vdx file")?;
            crate::explorer::open(&path)?;
            return Ok(false);
        }
        "run" => {
            let all = parts.iter().any(|part| part == "--all");
            let mut selected = None;
            for part in &parts {
                match part.as_str() {
                    "--fast" => selected = Some(Mode::Fast),
                    "--balanced" => selected = Some(Mode::Balanced),
                    "--neutron" => selected = Some(Mode::Neutron),
                    "--hadron" => selected = Some(Mode::Hadron),
                    "--byteplane" | "--planes" => selected = Some(Mode::BytePlane4),
                    _ => {}
                }
            }
            let modes = if all {
                vec![Mode::Fast, Mode::Balanced, Mode::Neutron]
            } else {
                match selected {
                    Some(mode) => vec![mode],
                    None => vec![Mode::Fast, Mode::Balanced],
                }
            };
            crate::bench_suite::run(22, true, &modes)?;
            return Ok(false);
        }
        "tools" => {
            crate::tools::run(crate::tools::ToolsArgs {
                download: parts.iter().any(|part| part == "--download"),
                verify: true,
            })?;
            return Ok(false);
        }
        _ => {
            println!("unknown command: {command} (type `help`)");
        }
    }
    Ok(false)
}

fn print_help() {
    println!(
        "\
Commands
  cmprs <path...> [--fast|--balanced|--neutron|--hadron|--byteplane]
                              no mode = automatic trial (recommended for folders)
  dc <archive.vdx> [destination] [--force]
  open <archive.vdx>          keyboard archive explorer
  run --benchmrk [--all|--fast|--balanced|--neutron|--hadron|--byteplane]
                              benchmark tiers (22 cases)
  tools [--download]          check or download zstd + WinRAR
  clear / cls                 clear screen
  exit / quit                 leave interactive mode

Terminal mode
  implode cmprs <path...>    same operation without the interactive screen
  implode dc <archive.vdx>   decompress/extract
  implode open <archive.vdx>
  implode run --benchmrk
"
    );
}

fn compress_interactive(paths: &[PathBuf], mode: Mode, auto_mode: bool) -> Result<()> {
    let started = Instant::now();
    if paths.is_empty() {
        anyhow::bail!("nothing to compress");
    }
    let output = bundle::default_archive_path(paths);
    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    if paths.len() == 1 && paths[0].is_file() && crate::is_archive_input(&paths[0]) {
        let args = crate::RecompressArgs {
            input: paths[0].clone(),
            output: Some(output.clone()),
            codec: "auto".into(),
            level: None,
            pool_mb: 64.0,
            chunk_kb: 1024,
            dry_run: false,
            verify: true,
            force: false,
            json: false,
            quiet: false,
            progress: false,
            no_progress: true,
            preserve_container: false,
        };
        return crate::convert_archive_to_vdx(&args, &output, mode, 0);
    }
    if output.exists() {
        anyhow::bail!(
            "output already exists (remove it or choose another path): {}",
            output.display()
        );
    }

    let payload = if paths.len() == 1 && paths[0].is_file() {
        std::fs::read(&paths[0]).with_context(|| format!("read {}", paths[0].display()))?
    } else {
        bundle::pack(paths)?
    };
    let mut mode = mode;
    if auto_mode {
        mode = crate::mode_choice::choose_bundle_mode(&payload, mode);
    }
    let source_name = if paths.len() == 1 {
        paths[0]
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "archive".into())
    } else {
        "archive".into()
    };
    let name = if paths.len() == 1 {
        paths[0].display().to_string()
    } else {
        format!("{} items", paths.len())
    };

    let level = match mode {
        Mode::Neutron => 2,
        Mode::Balanced => 2,
        Mode::Hadron => 2,
        _ => 0,
    };
    let mut options = CompressOptions::new(mode, level);
    options.name = source_name;
    options.verify = true;
    // Let the engine use its normal automatic worker count. The dashboard has
    // its own time-based motion, so it must not trade compression speed for a
    // progress tick per chunk.
    options.threads = 0;

    let entropy = entropy_map(&payload, 128);
    let shared = Arc::new(Mutex::new(Snapshot::default()));
    let chunk_history = Arc::new(Mutex::new(Vec::<ChunkProgress>::with_capacity(256)));
    let progress_state = Arc::clone(&shared);
    let chunk_state = Arc::clone(&chunk_history);
    let observer: Arc<dyn Fn(ChunkProgress) + Send + Sync> = Arc::new(move |chunk| {
        if let Ok(mut history) = chunk_state.lock() {
            if history.len() < 512 {
                history.push(chunk);
            }
        }
        if let Ok(mut state) = progress_state.lock() {
            state.bytes_in = state.bytes_in.saturating_add(chunk.input_bytes);
            state.bytes_out = state.bytes_out.saturating_add(chunk.output_bytes);
            state.chunks_done = state.chunks_done.saturating_add(1);
            state.chunks_total = state.chunks_total.max(chunk.chunks_total);
        }
    });
    let (tx, rx) = mpsc::channel();
    let input_len = payload.len() as u64;
    std::thread::spawn(move || {
        let result = parallel::compress_with_observer(&payload, &options, Some(observer));
        let _ = tx.send(result);
    });

    // Start the clock after packing/reading: that work has no progress events,
    // and counting it would make the dashboard jump immediately on large folders.
    let ui_started = Instant::now();
    let min_visible = Duration::from_millis(900);
    let frame_time = Duration::from_millis(110);
    let mut stdout = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(stdout, Hide)?;
    clear_screen(&mut stdout)?;
    let output_label = output.display().to_string();
    let mode_label = mode.as_str();
    let mut tick = 0usize;
    let mut outcome = None;
    loop {
        if outcome.is_none() {
            if let Ok(value) = rx.try_recv() {
                outcome = Some(value);
            }
        }
        let elapsed = ui_started.elapsed();
        let state = shared.lock().map(|state| *state).unwrap_or_default();
        let finished = outcome.is_some();
        let failed = matches!(&outcome, Some(Err(_)));
        let progress = if finished {
            1.0
        } else if input_len == 0 {
            0.0
        } else {
            (state.bytes_in as f64 / input_len as f64).clamp(0.0, 1.0)
        };
        let mut chunks = chunk_history
            .lock()
            .map(|history| history.clone())
            .unwrap_or_default();
        chunks.sort_by_key(|chunk| chunk.index);
        draw_progress(
            &mut stdout,
            &name,
            &entropy,
            &chunks,
            state,
            input_len,
            elapsed,
            progress,
            finished,
            failed,
            tick,
            mode_label,
            &output_label,
        )?;
        tick = tick.wrapping_add(1);
        if finished && (failed || elapsed >= min_visible) {
            break;
        }
        std::thread::sleep(frame_time);
    }
    let _ = execute!(stdout, Show, ResetColor);
    let _ = terminal::disable_raw_mode();

    let (file, report) = outcome.expect("compression loop ended without a result")?;
    let tmp = output.with_extension("vdx.tmp");
    std::fs::write(&tmp, &file).with_context(|| format!("write {}", tmp.display()))?;
    if let Some(input) = paths.first() {
        crate::preserve_compact_source_extension(&tmp, input)?;
    }
    // Windows rename does not replace an existing file. The new archive is
    // already complete at this point, so replacing the previous archive is
    // safe and makes a rerun after changing modes behave as expected.
    if output.exists() {
        std::fs::remove_file(&output)
            .with_context(|| format!("replace existing {}", output.display()))?;
    }
    std::fs::rename(&tmp, &output)
        .with_context(|| format!("move {} into place", output.display()))?;
    println!(
        "\r\n{}  {:.1}% of original · {} saved · {:.2}s",
        output.display(),
        report.ratio() * 100.0,
        report.saved(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}

fn entropy_map(data: &[u8], blocks: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(blocks);
    if data.is_empty() {
        return vec![0; blocks];
    }
    for block in 0..blocks {
        let start = data.len() * block / blocks;
        let end = data.len() * (block + 1) / blocks;
        let slice = &data[start..end];
        let mut counts = [0usize; 256];
        for &byte in slice {
            counts[byte as usize] += 1;
        }
        let total = slice.len().max(1) as f64;
        let mut entropy = 0.0f64;
        for &count in &counts {
            if count > 0 {
                let p = count as f64 / total;
                entropy -= p * p.log2();
            }
        }
        out.push((entropy / 8.0 * 255.0).clamp(0.0, 255.0) as u8);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn draw_progress(
    stdout: &mut io::Stdout,
    name: &str,
    entropy: &[u8],
    chunk_events: &[ChunkProgress],
    state: Snapshot,
    input_len: u64,
    elapsed: Duration,
    progress: f64,
    finished: bool,
    failed: bool,
    tick: usize,
    mode: &str,
    output: &str,
) -> Result<()> {
    let (term_width, term_height) = terminal::size().unwrap_or((100, 30));
    let width = usize::from(term_width).max(24);
    let height = usize::from(term_height).max(12);
    let cols = width.saturating_sub(2).max(12);
    let bar_width = width.saturating_sub(10).max(10);
    let percent = progress.clamp(0.0, 1.0);
    let filled = (percent * bar_width as f64).round() as usize;
    let ratio = if state.bytes_in == 0 {
        0.0
    } else {
        state.bytes_out as f64 / state.bytes_in as f64 * 100.0
    };
    let elapsed_s = elapsed.as_secs_f64().max(0.001);
    let speed = (state.bytes_in as f64 / (1 << 20) as f64) / elapsed_s;
    let chunks = if state.chunks_total == 0 {
        format!("{}/?", state.chunks_done)
    } else {
        format!("{}/{}", state.chunks_done, state.chunks_total)
    };
    let river_rows = if height >= 24 {
        3
    } else if height >= 20 {
        2
    } else {
        1
    };
    let heat_rows = if height >= 24 {
        4
    } else if height >= 20 {
        3
    } else {
        1
    };
    let gap = usize::from(height >= 18);
    let status_color = if failed {
        Color::Rgb {
            r: 255,
            g: 100,
            b: 100,
        }
    } else if finished {
        Color::Rgb {
            r: 126,
            g: 231,
            b: 170,
        }
    } else {
        Color::Rgb {
            r: 170,
            g: 180,
            b: 198,
        }
    };
    let mut row = 0usize;

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetAttribute(Attribute::Bold),
        SetForegroundColor(Color::Rgb {
            r: 96,
            g: 165,
            b: 250
        }),
        Print(" IMPLODE "),
        SetForegroundColor(Color::Rgb {
            r: 230,
            g: 232,
            b: 238
        }),
        Print("// "),
        Print(clip(name, width.saturating_sub(12))),
        SetAttribute(Attribute::Reset),
        ResetColor
    )?;
    row += 1;

    line_clear(stdout, row)?;
    let phase = if failed {
        "failed"
    } else if finished {
        "finalizing"
    } else {
        "compressing"
    };
    let status = format!(
        " {} mode {:<9} phase {:<11} {:>6.1} MB/s  chunks {:<7} {:>5.1}s",
        spinner(tick),
        mode,
        phase,
        speed,
        chunks,
        elapsed_s
    );
    queue!(
        stdout,
        SetForegroundColor(status_color),
        Print(clip(&status, width)),
        ResetColor
    )?;
    row += 1;

    line_clear(stdout, row)?;
    queue!(stdout, Print(" "))?;
    for index in 0..bar_width {
        let value = (index as f64 / bar_width as f64 * 255.0) as u8;
        let color = if index < filled {
            heat(value, true)
        } else {
            heat(value, false)
        };
        queue!(
            stdout,
            SetForegroundColor(color),
            Print(if index < filled { "█" } else { "░" })
        )?;
    }
    queue!(
        stdout,
        ResetColor,
        SetForegroundColor(Color::Rgb {
            r: 230,
            g: 232,
            b: 238
        }),
        Print(format!(" {:>5.1}%", percent * 100.0))
    )?;
    row += 1;

    row += gap; // spacer

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetForegroundColor(Color::Rgb {
            r: 126,
            g: 184,
            b: 255
        }),
        SetAttribute(Attribute::Bold),
        Print(" BYTE RIVER"),
        SetAttribute(Attribute::Reset),
        SetForegroundColor(Color::DarkGrey),
        Print("  entropy flow · live"),
        ResetColor
    )?;
    row += 1;

    if !entropy.is_empty() {
        for band in 0..river_rows {
            line_clear(stdout, row)?;
            queue!(stdout, Print(" "))?;
            for column in 0..cols {
                let source = (column * entropy.len() / cols + tick * 2 + band * 11) % entropy.len();
                let wave = ((tick as f64 * 0.23 + column as f64 * 0.19 + band as f64 * 1.4).sin()
                    * 0.5
                    + 0.5) as f32;
                let value = (entropy[source] as f32 * (0.35 + 0.65 * wave)) as u8;
                let active = finished || column as f64 / cols as f64 <= percent;
                queue!(
                    stdout,
                    SetForegroundColor(heat(value, active)),
                    Print(river_cell(value))
                )?;
            }
            row += 1;
        }
    }

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetForegroundColor(Color::Rgb {
            r: 126,
            g: 231,
            b: 170
        }),
        SetAttribute(Attribute::Bold),
        Print(" CHUNK SAVINGS"),
        SetAttribute(Attribute::Reset),
        SetForegroundColor(Color::DarkGrey),
        Print("  green saved · red grew"),
        ResetColor
    )?;
    row += 1;

    line_clear(stdout, row)?;
    queue!(stdout, Print(" "))?;
    let first_chunk = chunk_events.len().saturating_sub(cols);
    let visible = &chunk_events[first_chunk..];
    for chunk in visible {
        let saved = if chunk.input_bytes == 0 {
            0.0
        } else {
            1.0 - chunk.output_bytes as f64 / chunk.input_bytes as f64
        };
        queue!(stdout, SetForegroundColor(savings_color(saved)), Print("█"))?;
    }
    for _ in visible.len()..cols {
        queue!(
            stdout,
            SetForegroundColor(Color::Rgb {
                r: 48,
                g: 54,
                b: 68
            }),
            Print("░")
        )?;
    }
    row += 1;

    row += gap; // spacer

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetForegroundColor(Color::Rgb {
            r: 255,
            g: 209,
            b: 102
        }),
        SetAttribute(Attribute::Bold),
        Print(" ENTROPY HEATMAP"),
        SetAttribute(Attribute::Reset),
        SetForegroundColor(Color::DarkGrey),
        Print("  byte distribution"),
        ResetColor
    )?;
    row += 1;

    if !entropy.is_empty() {
        let playhead = (percent * cols as f64) as usize;
        for band in 0..heat_rows {
            line_clear(stdout, row)?;
            queue!(stdout, Print(" "))?;
            for column in 0..cols {
                let source = (column * entropy.len() / cols + band * 9 + tick / 2) % entropy.len();
                let pulse = ((tick as f64 * 0.31 + column as f64 * 0.14 + band as f64 * 1.9).sin()
                    * 0.5
                    + 0.5) as f32;
                let value = (entropy[source] as f32 * (0.55 + 0.45 * pulse)) as u8;
                let active = finished || column as f64 / cols as f64 <= percent;
                if !finished && column == playhead {
                    queue!(
                        stdout,
                        SetForegroundColor(Color::Rgb {
                            r: 255,
                            g: 255,
                            b: 255
                        }),
                        Print("│")
                    )?;
                } else {
                    queue!(
                        stdout,
                        SetForegroundColor(heat(value, active)),
                        Print(heat_cell(value))
                    )?;
                }
            }
            row += 1;
        }
    }

    row += gap; // spacer

    line_clear(stdout, row)?;
    let stats = format!(
        " input {}/{}   output {}   ratio {:.1}%",
        human(state.bytes_in),
        human(input_len),
        human(state.bytes_out),
        ratio
    );
    queue!(
        stdout,
        SetForegroundColor(Color::Rgb {
            r: 230,
            g: 232,
            b: 238
        }),
        Print(clip(&stats, width)),
        ResetColor
    )?;
    row += 1;

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetForegroundColor(Color::DarkGrey),
        Print(" archive "),
        SetForegroundColor(Color::Rgb {
            r: 126,
            g: 184,
            b: 255
        }),
        Print(clip(output, width.saturating_sub(10))),
        ResetColor
    )?;
    row += 1;

    line_clear(stdout, row)?;
    queue!(
        stdout,
        SetForegroundColor(Color::DarkGrey),
        Print(clip(" verify on  ·  lossless  ·  Implode .vdx", width)),
        ResetColor
    )?;
    stdout.flush()?;
    Ok(())
}

fn line_clear(stdout: &mut io::Stdout, row: usize) -> Result<()> {
    queue!(stdout, MoveTo(0, row as u16), Clear(ClearType::CurrentLine))?;
    Ok(())
}

fn clip(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('…');
    clipped
}

fn river_cell(value: u8) -> &'static str {
    const CELLS: [&str; 9] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
    CELLS[((value as usize) * 8 / 255).min(8)]
}

fn heat_cell(value: u8) -> &'static str {
    const CELLS: [&str; 5] = [" ", "░", "▒", "▓", "█"];
    CELLS[((value as usize) * 4 / 255).min(4)]
}

fn mix(from: (u8, u8, u8), to: (u8, u8, u8), amount: f32) -> (u8, u8, u8) {
    let amount = amount.clamp(0.0, 1.0);
    (
        (from.0 as f32 + (to.0 as f32 - from.0 as f32) * amount) as u8,
        (from.1 as f32 + (to.1 as f32 - from.1 as f32) * amount) as u8,
        (from.2 as f32 + (to.2 as f32 - from.2 as f32) * amount) as u8,
    )
}

fn savings_color(saved: f64) -> Color {
    let saved = saved.clamp(-1.0, 1.0) as f32;
    let amount = ((saved + 1.0) / 2.0).clamp(0.0, 1.0);
    let (r, g, b) = if amount < 0.5 {
        mix((255, 93, 115), (255, 209, 102), amount * 2.0)
    } else {
        mix((255, 209, 102), (46, 196, 182), (amount - 0.5) * 2.0)
    };
    Color::Rgb { r, g, b }
}

fn heat(value: u8, bright: bool) -> Color {
    let mut amount = value as f32 / 255.0;
    if !bright {
        amount *= 0.34;
    }
    let (r, g, b) = if amount < 0.33 {
        mix((20, 52, 96), (46, 196, 182), amount / 0.33)
    } else if amount < 0.66 {
        mix((46, 196, 182), (255, 209, 102), (amount - 0.33) / 0.33)
    } else {
        mix((255, 209, 102), (255, 93, 115), (amount - 0.66) / 0.34)
    };
    Color::Rgb { r, g, b }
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

fn clear_screen(stdout: &mut io::Stdout) -> Result<()> {
    execute!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
    stdout.flush()?;
    Ok(())
}

fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in line.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            (None, c) => current.push(c),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}
