//! Plain multi-file Implode bundles.
//!
//! A bundle is packed first, then compressed as the payload of a normal `.vdx`.
//! The on-disk bundle format is intentionally simple and independently readable:
//!
//! ```text
//! "IDXB1" | entry_count:u64 | repeated {
//!   kind:u8 (0 dir, 1 file) | name_len:u32 | name | size:u64 | bytes
//! }
//! ```
//!
//! Paths use `/`, are relative, and are rejected on extraction if they escape
//! the destination directory.

use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

pub const MAGIC: &[u8; 5] = b"IDXB1";

/// Default path for a compressed archive.
///
/// The archive is written beside its input, never in whatever directory the
/// process happened to be started from. A single file loses its old extension
/// (`notes.txt` -> `notes.vdx`); a folder keeps its name (`3D test` ->
/// `3D test.vdx`). Several inputs become `archive.vdx` beside the first one.
pub fn default_archive_path(inputs: &[PathBuf]) -> PathBuf {
    let first = match inputs.first() {
        Some(path) => path,
        None => return PathBuf::from("archive.vdx"),
    };
    let parent = first.parent().filter(|parent| !parent.as_os_str().is_empty());
    let stem = if inputs.len() > 1 {
        "archive".to_string()
    } else if first.is_dir() {
        first
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "archive".to_string())
    } else {
        first
            .file_stem()
            .or_else(|| first.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "archive".to_string())
    };
    let filename = format!("{stem}.vdx");
    let candidate = match parent {
        Some(parent) => parent.join(&filename),
        None => PathBuf::from(&filename),
    };
    // Do not make `foo.vdx` a request to overwrite itself when the user
    // compresses an already-compressed container.
    if candidate == *first {
        let filename = format!("{}.vdx", first.file_name().unwrap_or_default().to_string_lossy());
        match parent {
            Some(parent) => parent.join(filename),
            None => PathBuf::from(filename),
        }
    } else {
        candidate
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
}

struct RawEntry {
    path: String,
    is_dir: bool,
    data: Vec<u8>,
}

/// Build a bundle from already-decoded archive entries.
///
/// Used by archive import: a ZIP becomes one `.vdx` whose payload is an
/// `IDXB1` bundle, so entry names and directory structure survive without
/// extracting to disk.
pub fn pack_files(entries_in: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut entries: Vec<RawEntry> = entries_in
        .into_iter()
        .map(|(path, data)| RawEntry { path, is_dir: false, data })
        .collect();
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    for pair in entries.windows(2) {
        if pair[0].path == pair[1].path {
            bail!("duplicate bundle entry: {}", pair[0].path);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for entry in entries {
        safe_relative_path(&entry.path)?;
        let name = entry.path.as_bytes();
        out.push(1);
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&(entry.data.len() as u64).to_le_bytes());
        out.extend_from_slice(&entry.data);
    }
    Ok(out)
}

pub fn pack(inputs: &[PathBuf]) -> Result<Vec<u8>> {
    let mut entries = Vec::new();
    for input in inputs {
        if !input.exists() {
            bail!("input does not exist: {}", input.display());
        }
        let root_name = input
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "item".to_string());
        if input.is_dir() {
            entries.push(RawEntry {
                path: root_name.clone(),
                is_dir: true,
                data: Vec::new(),
            });
            for item in walkdir::WalkDir::new(input).min_depth(1).follow_links(false) {
                let item = item?;
                if item.file_type().is_symlink() {
                    bail!("symbolic links are not supported: {}", item.path().display());
                }
                let relative = item
                    .path()
                    .strip_prefix(input)
                    .context("bundle path escaped its root")?;
                let suffix = portable_path(relative)?;
                let path = format!("{root_name}/{suffix}");
                if item.file_type().is_dir() {
                    entries.push(RawEntry { path, is_dir: true, data: Vec::new() });
                } else {
                    let data = std::fs::read(item.path())
                        .with_context(|| format!("read {}", item.path().display()))?;
                    entries.push(RawEntry { path, is_dir: false, data });
                }
            }
        } else {
            let data = std::fs::read(input)
                .with_context(|| format!("read {}", input.display()))?;
            entries.push(RawEntry { path: root_name, is_dir: false, data });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    for pair in entries.windows(2) {
        if pair[0].path == pair[1].path {
            bail!("duplicate bundle entry: {}", pair[0].path);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for entry in entries {
        let name = entry.path.as_bytes();
        out.push(if entry.is_dir { 0 } else { 1 });
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&(entry.data.len() as u64).to_le_bytes());
        out.extend_from_slice(&entry.data);
    }
    Ok(out)
}

pub fn list(bytes: &[u8]) -> Result<Vec<Entry>> {
    let mut cursor = Cursor::new(bytes);
    let mut magic = [0u8; 5];
    cursor.read_exact(&mut magic)?;
    if &magic != MAGIC {
        bail!("not an Implode bundle");
    }
    let count = read_u64(&mut cursor)?;
    let mut entries = Vec::new();
    for _ in 0..count {
        let mut kind = [0u8; 1];
        cursor.read_exact(&mut kind)?;
        let name_len = read_u32(&mut cursor)? as usize;
        if name_len == 0 || name_len > 1024 * 1024 {
            bail!("invalid bundle path length");
        }
        let mut name = vec![0u8; name_len];
        cursor.read_exact(&mut name)?;
        let path = String::from_utf8(name).context("bundle path is not UTF-8")?;
        safe_relative_path(&path)?;
        let size = read_u64(&mut cursor)?;
        entries.push(Entry { path, size, is_dir: kind[0] == 0 });
        cursor.set_position(cursor.position().saturating_add(size));
    }
    Ok(entries)
}

pub fn unpack(bytes: &[u8], destination: &Path) -> Result<Vec<String>> {
    let mut cursor = Cursor::new(bytes);
    let mut magic = [0u8; 5];
    cursor.read_exact(&mut magic)?;
    if &magic != MAGIC {
        bail!("not an Implode bundle");
    }
    let count = read_u64(&mut cursor)?;
    std::fs::create_dir_all(destination)?;
    let mut written = Vec::new();
    for _ in 0..count {
        let mut kind = [0u8; 1];
        cursor.read_exact(&mut kind)?;
        let name_len = read_u32(&mut cursor)? as usize;
        if name_len == 0 || name_len > 1024 * 1024 {
            bail!("invalid bundle path length");
        }
        let mut name = vec![0u8; name_len];
        cursor.read_exact(&mut name)?;
        let path = String::from_utf8(name).context("bundle path is not UTF-8")?;
        let relative = safe_relative_path(&path)?;
        let size = read_u64(&mut cursor)? as usize;
        let target = destination.join(&relative);
        if kind[0] == 0 {
            std::fs::create_dir_all(&target)?;
        } else {
            let start = cursor.position() as usize;
            let end = start.checked_add(size).context("bundle entry too large")?;
            let data = bytes.get(start..end).context("truncated bundle entry")?;
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, data)?;
            cursor.set_position(end as u64);
            written.push(path);
        }
    }
    Ok(written)
}

pub fn is_bundle(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

fn safe_relative_path(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    let mut safe = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) if part != "." && part != ".." => safe.push(part),
            _ => bail!("unsafe bundle path: {name}"),
        }
    }
    if safe.as_os_str().is_empty() || path.is_absolute() {
        bail!("unsafe bundle path: {name}");
    }
    Ok(safe)
}

fn portable_path(path: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(
                part.to_str()
                    .context("bundle path is not valid UTF-8")?
                    .to_string(),
            ),
            _ => bail!("invalid bundle path"),
        }
    }
    if parts.is_empty() {
        bail!("empty bundle path");
    }
    Ok(parts.join("/"))
}

fn read_u32(cursor: &mut Cursor<&[u8]>) -> Result<u32> {
    let mut bytes = [0u8; 4];
    cursor.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(cursor: &mut Cursor<&[u8]>) -> Result<u64> {
    let mut bytes = [0u8; 8];
    cursor.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}
