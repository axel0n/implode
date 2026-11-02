use std::io::{self, BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::execute;
use crossterm::style::{
    Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor,
};
use crossterm::terminal::{self, Clear, ClearType};
use implode_core::parallel::CompressOptions;
use implode_core::stream::{self, Control};
use implode_core::Mode;

use crate::bundle;

const LOGO: &str = r#"
 ██╗███╗   ███╗██████╗ ██╗      ██████╗ ██████╗ ███████╗
 ██║████╗ ████║██╔══██╗██║     ██╔═══██╗██╔══██╗██╔════╝
 ██║██╔████╔██║██████╔╝██║     ██║   ██║██║  ██║█████╗
 ██║██║╚██╔╝██║██╔═══╝ ██║     ██║   ██║██║  ██║██╔══╝
 ██║██║ ╚═╝ ██║██║     ███████╗╚██████╔╝██████╔╝███████╗
 ╚═╝╚═╝     ╚═╝╚═╝     ╚══════╝ ╚═════╝ ╚═════╝ ╚══════╝
"#;

#[derive(Clone, Copy)]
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
        SetForegroundColor(Color::Rgb { r: 96, g: 165, b: 250 }),
        SetAttribute(Attribute::Bold),
        Print(LOGO),
        ResetColor,
        SetAttribute(Attribute::Reset),
        Print("\r\n"),
        SetForegroundColor(Color::Rgb { r: 230, g: 232, b: 238 }),
        Print("axel0n · Paul, the developer of Implode\r\n"),
        ResetColor,
        SetForegroundColor(Color::DarkGrey),
        Print("One engine. Your files. No cloud, no telemetry, no surprises.\r\n"),
        Print("Compression should be small, reversible, and yours.\r\n\r\n"),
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
            SetForegroundColor(Color::Rgb { r: 96, g: 165, b: 250 }),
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
                    SetForegroundColor(Color::Rgb { r: 255, g: 100, b: 100 }),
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
            let mut paths = Vec::new();
            for part in parts {
                match part.as_str() {
                    "--fast" => mode = Mode::Fast,
                    "--balanced" => mode = Mode::Balanced,
                    "--neutron" => mode = Mode::Neutron,
                    "--hadron" => mode = Mode::Hadron,
                    "--byteplane" | "--planes" => mode = Mode::BytePlane4,
                    _ if part.starts_with('-') => {}
                    _ => paths.push(PathBuf::from(part)),
                }
            }
            if paths.is_empty() {
                anyhow::bail!("cmprs needs at least one file or folder");
            }
            compress_interactive(&paths, mode)?;
            return Ok(false);
        }
        "dc" | "decompress" => {
            if parts.is_empty() {
                anyhow::bail!("dc needs a .vdx file");
            }
            let input = PathBuf::from(&parts[0]);
            let destination = parts.get(1).map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from("restored")
            });
            let written = crate::explorer::extract_to(&input, &destination)?;
            println!("restored {} item(s) to {}", written.len(), destination.display());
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
            let full = !parts.iter().any(|part| part == "--quick");
            crate::bench_suite::run(if full { 100 } else { 22 }, true)?;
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
  dc <archive.vdx> [destination]
  open <archive.vdx>          keyboard archive explorer
  run --benchmrk [--full]     benchmark (100 cases here, 22 in terminal)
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

fn compress_interactive(paths: &[PathBuf], mode: Mode) -> Result<()> {
    let started = Instant::now();
    let payload = if paths.len() == 1 && paths[0].is_file() {
        std::fs::read(&paths[0]).with_context(|| format!("read {}", paths[0].display()))?
    } else {
        bundle::pack(paths)?
    };
    let name = if paths.len() == 1 && paths[0].is_file() {
        paths[0].to_string_lossy().to_string()
    } else {
        paths[0]
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "archive".into())
    };
    let output = if paths.len() == 1 && paths[0].is_file() {
        PathBuf::from(format!("{name}.vdx"))
    } else {
        PathBuf::from(format!("{name}.vdx"))
    };
    let level = match mode {
        Mode::Neutron => 4,
        Mode::Balanced => 2,
        Mode::Hadron => 2,
        _ => 0,
    };
    let mut options = CompressOptions::new(mode, level);
    options.name = name.clone();
    options.verify = true;

    let entropy = entropy_map(&payload, 64);
    let shared = Arc::new(Mutex::new(Snapshot {
        bytes_in: 0,
        bytes_out: 0,
        chunks_done: 0,
        chunks_total: 0,
    }));
    let progress_state = Arc::clone(&shared);
    let (tx, rx) = mpsc::channel();
    let input_len = payload.len() as u64;
    std::thread::spawn(move || {
        let mut ctl = Control::new()
            .with_threads(options.threads)
            .with_input_len(input_len)
            .with_progress(move |progress| {
                if let Ok(mut state) = progress_state.lock() {
                    *state = Snapshot {
                        bytes_in: progress.bytes_in,
                        bytes_out: progress.bytes_out,
                        chunks_done: progress.chunks_done,
                        chunks_total: progress.chunks_total,
                    };
                }
            });
        let result = stream::compress_stream_to_vec(&payload, &options, &mut ctl);
        let _ = tx.send(result);
    });

    let mut stdout = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(stdout, Hide)?;
    let mut tick = 0usize;
    let result = loop {
        if let Ok(value) = rx.try_recv() {
            break value;
        }
        if let Ok(state) = shared.lock() {
            draw_progress(&mut stdout, &name, &entropy, *state, input_len, started.elapsed(), tick)?;
        }
        tick = tick.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(55));
    };
    let _ = execute!(stdout, Show, ResetColor);
    let _ = terminal::disable_raw_mode();

    let (file, report) = result?;
    let tmp = output.with_extension("vdx.tmp");
    std::fs::write(&tmp, &file)?;
    std::fs::rename(&tmp, &output)?;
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

fn draw_progress(
    stdout: &mut io::Stdout,
    name: &str,
    entropy: &[u8],
    state: Snapshot,
    input_len: u64,
    elapsed: Duration,
    tick: usize,
) -> Result<()> {
    let (width, height) = terminal::size().unwrap_or((100, 28));
    let width = width as usize;
    let ratio = if state.bytes_in == 0 {
        0.0
    } else {
        state.bytes_out as f64 / state.bytes_in as f64 * 100.0
    };
    let percent = if input_len == 0 {
        0.0
    } else {
        (state.bytes_in as f64 / input_len as f64).clamp(0.0, 1.0)
    };
    let bars = width.saturating_sub(4).max(10);
    let filled = (percent * bars as f64) as usize;
    execute!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
    execute!(
        stdout,
        SetForegroundColor(Color::Rgb { r: 96, g: 165, b: 250 }),
        SetAttribute(Attribute::Bold),
        Print(format!(" IMPLODE  //  {name}\r\n")),
        ResetColor,
        SetAttribute(Attribute::Reset),
        SetForegroundColor(Color::DarkGrey),
        Print(format!(
            " {} {:>6.1}%   {:.1}% ratio   {:.1} MB/s   {:.1}s\r\n\r\n",
            spinner(tick),
            percent * 100.0,
            ratio,
            (state.bytes_in as f64 / (1 << 20) as f64) / elapsed.as_secs_f64().max(0.001),
            elapsed.as_secs_f64()
        )),
        ResetColor
    )?;
    execute!(
        stdout,
        SetForegroundColor(Color::Rgb { r: 126, g: 184, b: 255 }),
        Print(" BYTE RIVER  "),
        ResetColor
    )?;
    for index in 0..bars {
        let source = index * entropy.len() / bars;
        let value = entropy.get(source).copied().unwrap_or(0);
        let done = index < filled;
        let color = heat(value, done);
        execute!(stdout, SetForegroundColor(color), Print("█"))?;
    }
    execute!(stdout, ResetColor, Print("\r\n"))?;
    execute!(stdout, SetForegroundColor(Color::DarkGrey), Print(" ENTROPY    "), ResetColor)?;
    for index in 0..bars {
        let source = index * entropy.len() / bars;
        let value = entropy.get(source).copied().unwrap_or(0);
        execute!(stdout, SetForegroundColor(heat(value, true)), Print("·"))?;
    }
    execute!(
        stdout,
        ResetColor,
        Print(format!(
            "\r\n\r\n {}/{} chunks   in {}   out {}   archive {} bytes\r\n",
            state.chunks_done,
            state.chunks_total,
            human(state.bytes_in),
            human(state.bytes_out),
            state.bytes_out
        )),
        SetForegroundColor(Color::DarkGrey),
        Print(format!(
            " {}",
            "─".repeat(width.saturating_sub(3))
        )),
        ResetColor
    )?;
    let _ = height;
    stdout.flush()?;
    Ok(())
}

fn heat(value: u8, bright: bool) -> Color {
    let base = if bright { 0.0 } else { 0.38 };
    let value = (value as f32 / 255.0 * (1.0 - base) + base).clamp(0.0, 1.0);
    Color::Rgb {
        r: (36.0 + 204.0 * value) as u8,
        g: (82.0 + 120.0 * value) as u8,
        b: (120.0 + 40.0 * value) as u8,
    }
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
