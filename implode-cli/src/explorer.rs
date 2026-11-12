use std::io::{self, IsTerminal, Write};
use std::path::Path;

use anyhow::{Context, Result};
use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};

use crate::bundle;

pub fn open(path: &Path) -> Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        anyhow::bail!(
            "the archive explorer needs a terminal; use `implode list` or `implode extract`"
        );
    }
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let (_header, _) = implode_core::format::Header::from_bytes(&bytes)?;
    let options = implode_core::parallel::DecompressOptions {
        verify_checksum: true,
        ..Default::default()
    };
    let (payload, _) = implode_core::parallel::decompress(&bytes, &options)?;
    let entries = if bundle::is_bundle(&payload) {
        bundle::list(&payload)?
    } else {
        let name = path
            .file_stem()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "output".into());
        vec![bundle::Entry {
            path: name,
            size: payload.len() as u64,
            is_dir: false,
        }]
    };
    run_tui(path, &entries, &payload)
}

fn run_tui(path: &Path, entries: &[bundle::Entry], payload: &[u8]) -> Result<()> {
    let mut stdout = io::stdout();
    terminal::enable_raw_mode()?;
    execute!(stdout, EnterAlternateScreen, Hide)?;
    let result = event_loop(&mut stdout, path, entries, payload);
    let _ = execute!(stdout, LeaveAlternateScreen, Show, ResetColor);
    let _ = terminal::disable_raw_mode();
    result
}

fn event_loop(
    stdout: &mut io::Stdout,
    path: &Path,
    entries: &[bundle::Entry],
    payload: &[u8],
) -> Result<()> {
    let mut selected = 0usize;
    let mut status = String::from("↑/↓ move  ·  e extract all  ·  q close");
    loop {
        draw(stdout, path, entries, selected, &status)?;
        let Event::Key(key) = event::read()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Up | KeyCode::Char('k') => {
                selected = selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                selected = (selected + 1).min(entries.len().saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => selected = 0,
            KeyCode::End | KeyCode::Char('G') => {
                selected = entries.len().saturating_sub(1)
            }
            KeyCode::Char('e') => {
                let destination = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| std::path::PathBuf::from("."));
                let written = if bundle::is_bundle(payload) {
                    bundle::unpack(payload, &destination)?
                } else {
                    std::fs::create_dir_all(&destination)?;
                    let name = entries
                        .first()
                        .map(|entry| entry.path.clone())
                        .unwrap_or_else(|| "output".into());
                    std::fs::write(destination.join(&name), payload)?;
                    vec![name]
                };
                status = format!(
                    "Extracted {} item{} to {}",
                    written.len(),
                    if written.len() == 1 { "" } else { "s" },
                    destination.display()
                );
            }
            _ => {}
        }
    }
}

fn draw(
    stdout: &mut io::Stdout,
    path: &Path,
    entries: &[bundle::Entry],
    selected: usize,
    status: &str,
) -> Result<()> {
    let (width, height) = terminal::size().unwrap_or((100, 30));
    let width = width as usize;
    let height = height as usize;
    execute!(stdout, MoveTo(0, 0), Clear(ClearType::All))?;
    execute!(
        stdout,
        SetForegroundColor(Color::Rgb { r: 96, g: 165, b: 250 }),
        SetAttribute(Attribute::Bold),
        Print("IMPLODE"),
        ResetColor,
        SetAttribute(Attribute::Reset),
        Print(format!("  {}\r\n", path.display()))
    )?;
    execute!(
        stdout,
        SetForegroundColor(Color::DarkGrey),
        Print(format!(
            "{} item{} · {} bytes\r\n\r\n",
            entries.len(),
            if entries.len() == 1 { "" } else { "s" },
            entries.iter().map(|entry| entry.size).sum::<u64>()
        )),
        ResetColor
    )?;
    let rows = height.saturating_sub(6).max(1);
    let start = selected.saturating_sub(rows.saturating_sub(1));
    for (index, entry) in entries.iter().enumerate().skip(start).take(rows) {
        let marker = if index == selected { "›" } else { " " };
        let kind = if entry.is_dir { "dir " } else { "file" };
        let size = if entry.is_dir {
            "     ".to_string()
        } else {
            format_size(entry.size)
        };
        if index == selected {
            execute!(
                stdout,
                SetForegroundColor(Color::Rgb { r: 126, g: 184, b: 255 }),
                SetAttribute(Attribute::Bold),
                Print(format!("{marker} {kind} {:<7} {}\r\n", size, entry.path)),
                ResetColor,
                SetAttribute(Attribute::Reset)
            )?;
        } else {
            execute!(
                stdout,
                Print(format!("{marker} {kind} {:<7} {}\r\n", size, entry.path))
            )?;
        }
    }
    execute!(stdout, MoveTo(0, height as u16 - 2))?;
    execute!(
        stdout,
        SetForegroundColor(Color::DarkGrey),
        Print(format!("{:<width$}\r\n", status, width = width.saturating_sub(1))),
        Print("q close · e extract all · ↑↓ navigate"),
        ResetColor
    )?;
    stdout.flush()?;
    Ok(())
}

pub fn extract_to(path: &Path, destination: &Path, overwrite: bool) -> Result<Vec<String>> {
    let bytes = std::fs::read(path)?;
    let options = implode_core::parallel::DecompressOptions {
        verify_checksum: true,
        ..Default::default()
    };
    let (payload, _) = implode_core::parallel::decompress(&bytes, &options)?;
    if bundle::is_bundle(&payload) {
        bundle::unpack_with(&payload, destination, overwrite)
    } else {
        std::fs::create_dir_all(destination)?;
        let name = path
            .file_stem()
            .map(|value| value.to_string_lossy().to_string())
            .unwrap_or_else(|| "output".into());
        let target = destination.join(&name);
        if target.exists() && !overwrite {
            anyhow::bail!(
                "extraction target already exists (use --force to overwrite): {}",
                target.display()
            );
        }
        std::fs::write(target, payload)?;
        Ok(vec![name])
    }
}

fn format_size(bytes: u64) -> String {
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
