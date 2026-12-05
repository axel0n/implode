//! Plain multi-file Implode bundles.
//!
//! A bundle is packed first, then compressed as the payload of a normal `.vdx`.
//! The on-disk bundle format is intentionally simple and independently readable:
//!
//! ```text
//! "IDXB1" | entry_count:u64 | repeated {
//!   kind:u8 (0 dir, 1 file) | name_len:u32 | name | size:u64 | bytes
//! }
//!
//! "IDXB2" uses the same layout but inserts a metadata blob before each
//! entry's bytes:
//!
//! ```text
//! "IDXB2" | entry_count:u64 | repeated {
//!   kind:u8 | name_len:u32 | name | size:u64 | meta_len:u32 | metadata | bytes
//! }
//! ```
//!
//! "IDXB3" adds a bundle-level metadata blob (currently the ZIP archive
//! comment) after the entry count:
//!
//! ```text
//! "IDXB3" | entry_count:u64 | archive_meta_len:u32 | archive_meta | repeated entries
//! ```
//!
//! Metadata is `modified:i64 | unix_mode:u32 | comment_len:u32 | comment |
//! extra_len:u32 | extra | external_attributes:u32 | system:u32`. It is
//! produced by ZIP import and used when extracting or exporting back to ZIP.
//!
//! Paths use `/`, are relative, and are rejected on extraction if they escape
//! the destination directory.

use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use anyhow::{bail, Context, Result};

pub const MAGIC: &[u8; 5] = b"IDXB1";
/// Extended bundle with per-entry metadata (timestamps and unix mode).
pub const MAGIC_V2: &[u8; 5] = b"IDXB2";
/// Extended bundle with per-entry and bundle-level metadata.
pub const MAGIC_V3: &[u8; 5] = b"IDXB3";

fn has_entry_metadata(magic: &[u8; 5]) -> bool {
    magic == MAGIC_V2 || magic == MAGIC_V3
}

fn is_v3(magic: &[u8; 5]) -> bool {
    magic == MAGIC_V3
}

fn read_meta(cursor: &mut Cursor<&[u8]>) -> Result<Vec<u8>> {
    let len = read_u32(cursor)? as usize;
    if len > 1024 * 1024 {
        bail!("bundle metadata too large");
    }
    let mut metadata = vec![0u8; len];
    cursor.read_exact(&mut metadata)?;
    Ok(metadata)
}

#[derive(Debug, Clone, Default)]
pub struct EntryMetadata {
    pub modified: i64,
    pub unix_mode: u32,
    pub comment: Vec<u8>,
    pub extra: Vec<u8>,
    /// Raw ZIP external attributes (Unix mode or DOS attributes in the high/low
    /// halves), retained so an export does not reinterpret the host system.
    pub external_attributes: u32,
    /// ZIP "version made by" system code (0 = DOS, 3 = Unix, ...).
    pub system: u32,
}

/// Build the binary per-entry metadata blob used by `IDXB2` and `IDXB3`.
pub fn encode_metadata(
    modified: i64,
    unix_mode: u32,
    comment: &[u8],
    extra: &[u8],
    external_attributes: u32,
    system: u32,
) -> Vec<u8> {
    let mut metadata = Vec::with_capacity(20 + comment.len() + extra.len());
    metadata.extend_from_slice(&modified.to_le_bytes());
    metadata.extend_from_slice(&unix_mode.to_le_bytes());
    metadata.extend_from_slice(&(comment.len() as u32).to_le_bytes());
    metadata.extend_from_slice(comment);
    metadata.extend_from_slice(&(extra.len() as u32).to_le_bytes());
    metadata.extend_from_slice(extra);
    metadata.extend_from_slice(&external_attributes.to_le_bytes());
    metadata.extend_from_slice(&system.to_le_bytes());
    metadata
}

fn decode_metadata(metadata: &[u8]) -> EntryMetadata {
    let mut out = EntryMetadata::default();
    if metadata.len() < 12 {
        return out;
    }
    out.modified = i64::from_le_bytes(metadata[0..8].try_into().unwrap());
    out.unix_mode = u32::from_le_bytes(metadata[8..12].try_into().unwrap());
    let mut cursor = Cursor::new(&metadata[12..]);
    if let Ok(len) = read_u32(&mut cursor) {
        let len = len as usize;
        let start = cursor.position() as usize;
        if let Some(end) = start.checked_add(len) {
            if end <= metadata.len().saturating_sub(12) {
                out.comment = metadata[12 + start..12 + end].to_vec();
                cursor.set_position(end as u64);
            }
        }
    }
    if let Ok(len) = read_u32(&mut cursor) {
        let len = len as usize;
        let start = cursor.position() as usize;
        if let Some(end) = start.checked_add(len) {
            if end <= metadata.len().saturating_sub(12) {
                out.extra = metadata[12 + start..12 + end].to_vec();
                cursor.set_position(end as u64);
            }
        }
    }
    out.external_attributes = read_u32(&mut cursor).unwrap_or(0);
    out.system = read_u32(&mut cursor).unwrap_or(0);
    out
}

pub fn apply_entry_metadata(path: &Path, metadata: &EntryMetadata) -> Result<()> {
    if metadata.modified > 0 {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(metadata.modified as u64);
        if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
            let _ = file.set_modified(time);
        }
    }
    #[cfg(unix)]
    if metadata.unix_mode != 0 {
        use std::os::unix::fs::PermissionsExt;
        // Never restore setuid/setgid/sticky from an archive: extraction may run as
        // root, and those bits turn a crafted entry into a privilege escalation.
        let permissions = std::fs::Permissions::from_mode(metadata.unix_mode & 0o777);
        let _ = std::fs::set_permissions(path, permissions);
    }
    #[cfg(windows)]
    if metadata.unix_mode != 0 {
        let readonly = metadata.unix_mode & 0o200 == 0;
        if let Ok(fs_metadata) = std::fs::metadata(path) {
            let mut permissions = fs_metadata.permissions();
            if permissions.readonly() != readonly {
                permissions.set_readonly(readonly);
                let _ = std::fs::set_permissions(path, permissions);
            }
        }
    }
    Ok(())
}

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
    let parent = first
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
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
        let filename = format!(
            "{}.vdx",
            first.file_name().unwrap_or_default().to_string_lossy()
        );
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

#[derive(Debug, Clone)]
pub struct BundleEntry {
    pub path: String,
    pub size: u64,
    pub is_dir: bool,
    pub data_offset: usize,
    pub metadata: EntryMetadata,
}

#[derive(Debug, Clone, Default)]
pub struct BundleContents {
    pub archive_comment: Vec<u8>,
    pub entries: Vec<BundleEntry>,
}

struct RawEntry {
    path: String,
    is_dir: bool,
    /// File to stream from when writing the payload; `None` for directories.
    source: Option<PathBuf>,
    size: u64,
    metadata: EntryMetadata,
}

fn metadata_for(path: &Path) -> Result<EntryMetadata> {
    let metadata = std::fs::metadata(path)?;
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let unix_mode = {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o7777
    };
    #[cfg(windows)]
    let unix_mode = if metadata.permissions().readonly() {
        0o444
    } else if metadata.is_dir() {
        0o755
    } else {
        0o644
    };
    #[cfg(not(any(unix, windows)))]
    let unix_mode = 0;
    Ok(EntryMetadata {
        modified,
        unix_mode,
        ..Default::default()
    })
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
                source: None,
                size: 0,
                metadata: metadata_for(input)?,
            });
            for item in walkdir::WalkDir::new(input)
                .min_depth(1)
                .follow_links(false)
            {
                let item = item?;
                if item.file_type().is_symlink() {
                    bail!(
                        "symbolic links are not supported: {}",
                        item.path().display()
                    );
                }
                let relative = item
                    .path()
                    .strip_prefix(input)
                    .context("bundle path escaped its root")?;
                let suffix = portable_path(relative)?;
                let path = format!("{root_name}/{suffix}");
                let metadata = metadata_for(item.path())?;
                if item.file_type().is_dir() {
                    entries.push(RawEntry {
                        path,
                        is_dir: true,
                        source: None,
                        size: 0,
                        metadata,
                    });
                } else {
                    let size = item
                        .metadata()
                        .with_context(|| format!("stat {}", item.path().display()))?
                        .len();
                    entries.push(RawEntry {
                        path,
                        is_dir: false,
                        source: Some(item.path().to_path_buf()),
                        size,
                        metadata,
                    });
                }
            }
        } else {
            let size = std::fs::metadata(input)
                .with_context(|| format!("stat {}", input.display()))?
                .len();
            entries.push(RawEntry {
                path: root_name,
                is_dir: false,
                source: Some(input.clone()),
                size,
                metadata: metadata_for(input)?,
            });
        }
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    for pair in entries.windows(2) {
        if pair[0].path == pair[1].path {
            bail!("duplicate bundle entry: {}", pair[0].path);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC_V3);
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // no archive-level comment
    for entry in entries {
        let name = entry.path.as_bytes();
        out.push(if entry.is_dir { 0 } else { 1 });
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(&entry.size.to_le_bytes());
        let metadata = encode_metadata(
            entry.metadata.modified,
            entry.metadata.unix_mode,
            &entry.metadata.comment,
            &entry.metadata.extra,
            entry.metadata.external_attributes,
            entry.metadata.system,
        );
        out.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        out.extend_from_slice(&metadata);
        if let Some(source) = entry.source {
            let mut file = std::fs::File::open(&source)
                .with_context(|| format!("read {}", source.display()))?;
            let copied = std::io::copy(&mut file, &mut out)
                .with_context(|| format!("read {}", source.display()))?;
            if copied != entry.size {
                bail!("file changed while packing: {}", source.display());
            }
        }
    }
    Ok(out)
}

/// Bundle preamble: whether entries carry metadata, the entry count, the archive comment.
fn parse_preamble(cursor: &mut Cursor<&[u8]>) -> Result<(bool, u64, Vec<u8>)> {
    let mut magic = [0u8; 5];
    cursor.read_exact(&mut magic)?;
    let entry_metadata = has_entry_metadata(&magic);
    if &magic != MAGIC && !entry_metadata {
        bail!("not an Implode bundle");
    }
    let count = read_u64(cursor)?;
    if count > 10_000_000 {
        bail!("bundle entry count is unreasonable");
    }
    let archive_comment = if is_v3(&magic) {
        let len = read_u32(cursor)? as usize;
        if len > 1024 * 1024 {
            bail!("bundle archive metadata too large");
        }
        let mut comment = vec![0u8; len];
        cursor.read_exact(&mut comment)?;
        comment
    } else {
        Vec::new()
    };
    Ok((entry_metadata, count, archive_comment))
}

/// One entry header, up to (not including) its data bytes.
fn parse_entry_header(
    cursor: &mut Cursor<&[u8]>,
    entry_metadata: bool,
) -> Result<(String, bool, u64, EntryMetadata)> {
    let mut kind = [0u8; 1];
    cursor.read_exact(&mut kind)?;
    let is_dir = match kind[0] {
        0 => true,
        1 => false,
        _ => bail!("invalid bundle entry kind"),
    };
    let name_len = read_u32(cursor)? as usize;
    if name_len == 0 || name_len > 1024 * 1024 {
        bail!("invalid bundle path length");
    }
    let mut name = vec![0u8; name_len];
    cursor.read_exact(&mut name)?;
    let path = String::from_utf8(name).context("bundle path is not UTF-8")?;
    safe_relative_path(&path)?;
    let size = read_u64(cursor)?;
    let metadata = if entry_metadata {
        decode_metadata(&read_meta(cursor)?)
    } else {
        EntryMetadata::default()
    };
    Ok((path, is_dir, size, metadata))
}

/// Parse a bundle without touching the filesystem.
pub fn parse(bytes: &[u8]) -> Result<BundleContents> {
    let mut cursor = Cursor::new(bytes);
    let (entry_metadata, count, archive_comment) = parse_preamble(&mut cursor)?;
    let mut entries = Vec::new();
    for _ in 0..count {
        let (path, is_dir, size, metadata) = parse_entry_header(&mut cursor, entry_metadata)?;
        let data_offset = cursor.position() as usize;
        let end = data_offset
            .checked_add(size.try_into().context("bundle entry too large")?)
            .context("bundle entry too large")?;
        if end > bytes.len() {
            bail!("truncated bundle entry");
        }
        entries.push(BundleEntry {
            path,
            size,
            is_dir,
            data_offset,
            metadata,
        });
        cursor.set_position(end as u64);
    }
    Ok(BundleContents {
        archive_comment,
        entries,
    })
}

pub fn list(bytes: &[u8]) -> Result<Vec<Entry>> {
    Ok(parse(bytes)?
        .entries
        .into_iter()
        .map(|entry| Entry {
            path: entry.path,
            size: entry.size,
            is_dir: entry.is_dir,
        })
        .collect())
}

pub fn unpack(bytes: &[u8], destination: &Path) -> Result<Vec<String>> {
    unpack_with(bytes, destination, true)
}

pub fn unpack_with(bytes: &[u8], destination: &Path, overwrite: bool) -> Result<Vec<String>> {
    unpack_selected_with(bytes, destination, &[], overwrite)
}

pub fn unpack_selected_with(
    bytes: &[u8],
    destination: &Path,
    selected: &[String],
    overwrite: bool,
) -> Result<Vec<String>> {
    let mut unpacker = Unpacker::new(destination, selected, overwrite)?;
    unpacker.feed(bytes)?;
    unpacker.finish()
}

/// Streaming extractor: feed it the decoded bundle bytes in any slicing and it writes
/// each entry to disk as its bytes arrive. Memory stays at one entry header plus one
/// write buffer, so a multi-gigabyte bundle never has to exist in RAM or in a temp file.
pub struct Unpacker {
    destination: PathBuf,
    overwrite: bool,
    selected: Vec<String>,
    matched: Vec<bool>,
    /// Header bytes that straddle two `feed` calls.
    pending: Vec<u8>,
    /// `None` until the preamble is parsed; then whether entries carry metadata.
    entry_metadata: Option<bool>,
    entries_left: u64,
    current: Option<OpenEntry>,
    written: Vec<String>,
}

struct OpenEntry {
    path: String,
    target: PathBuf,
    /// `None` when the entry is skipped by the selection.
    out: Option<std::io::BufWriter<std::fs::File>>,
    remaining: u64,
    metadata: EntryMetadata,
}

fn wants_more_bytes(e: &anyhow::Error) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof)
}

impl Unpacker {
    pub fn new(destination: &Path, selected: &[String], overwrite: bool) -> Result<Self> {
        if destination.exists() && !destination.is_dir() {
            bail!(
                "extraction destination is a file, not a directory: {}",
                destination.display()
            );
        }
        let selected: Vec<String> = selected
            .iter()
            .map(|name| name.trim_matches('/').to_string())
            .filter(|name| !name.is_empty())
            .collect();
        std::fs::create_dir_all(destination)?;
        Ok(Self {
            destination: destination.to_path_buf(),
            overwrite,
            matched: vec![false; selected.len()],
            selected,
            pending: Vec::new(),
            entry_metadata: None,
            entries_left: 0,
            current: None,
            written: Vec::new(),
        })
    }

    pub fn feed(&mut self, mut data: &[u8]) -> Result<()> {
        loop {
            if let Some(entry) = self.current.as_mut() {
                let take = entry.remaining.min(data.len() as u64) as usize;
                if let Some(out) = entry.out.as_mut() {
                    out.write_all(&data[..take])
                        .with_context(|| format!("write {}", entry.target.display()))?;
                }
                entry.remaining -= take as u64;
                data = &data[take..];
                if entry.remaining > 0 {
                    return Ok(());
                }
                self.close_entry()?;
                continue;
            }
            if data.is_empty() {
                return Ok(());
            }
            if self.entry_metadata.is_some() && self.entries_left == 0 {
                bail!("trailing bytes after the last bundle entry");
            }
            // Parse straight from `data` when nothing is pending; only a header split
            // across two calls is copied.
            let from_pending = !self.pending.is_empty();
            if from_pending {
                self.pending.extend_from_slice(data);
            }
            let src: &[u8] = if from_pending { &self.pending } else { data };
            let mut cursor = Cursor::new(src);
            let parsed = match self.entry_metadata {
                None => parse_preamble(&mut cursor).map(|(meta, count, _)| {
                    self.entry_metadata = Some(meta);
                    self.entries_left = count;
                    None
                }),
                Some(meta) => parse_entry_header(&mut cursor, meta).map(Some),
            };
            let used = cursor.position() as usize;
            let header = match parsed {
                Ok(header) => header,
                Err(e) if wants_more_bytes(&e) => {
                    if !from_pending {
                        self.pending.extend_from_slice(data);
                    }
                    return Ok(());
                }
                Err(e) => return Err(e),
            };
            let carry = if from_pending {
                let rest = self.pending.split_off(used);
                self.pending.clear();
                Some(rest)
            } else {
                data = &data[used..];
                None
            };
            if let Some((path, is_dir, size, metadata)) = header {
                self.entries_left -= 1;
                self.open_entry(path, is_dir, size, metadata)?;
            }
            // The rest of a straddling header's call: `pending` is empty again, so this
            // nests at most one level.
            if let Some(rest) = carry {
                return self.feed(&rest);
            }
        }
    }

    fn is_selected(&mut self, path: &str) -> bool {
        if self.selected.is_empty() {
            return true;
        }
        let mut hit = false;
        for (name, matched) in self.selected.iter().zip(self.matched.iter_mut()) {
            if path == name || path.starts_with(&format!("{name}/")) {
                *matched = true;
                hit = true;
            }
        }
        hit
    }

    fn open_entry(
        &mut self,
        path: String,
        is_dir: bool,
        size: u64,
        metadata: EntryMetadata,
    ) -> Result<()> {
        let wanted = self.is_selected(&path);
        let relative = safe_relative_path(&path)?;
        let target = self.destination.join(&relative);
        if is_dir {
            if wanted {
                reject_symlink_components(&self.destination, &relative)?;
                std::fs::create_dir_all(&target)?;
                apply_entry_metadata(&target, &metadata)?;
            }
            return Ok(());
        }
        let out = if wanted {
            reject_symlink_components(&self.destination, &relative)?;
            if target.exists() && !self.overwrite {
                bail!(
                    "extraction target already exists (use --force to overwrite): {}",
                    target.display()
                );
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let file = std::fs::File::create(&target)
                .with_context(|| format!("create {}", target.display()))?;
            Some(std::io::BufWriter::with_capacity(
                size.clamp(1, 1 << 20) as usize,
                file,
            ))
        } else {
            None
        };
        self.current = Some(OpenEntry {
            path,
            target,
            out,
            remaining: size,
            metadata,
        });
        Ok(())
    }

    fn close_entry(&mut self) -> Result<()> {
        let Some(entry) = self.current.take() else {
            return Ok(());
        };
        if let Some(out) = entry.out {
            out.into_inner()
                .map_err(|e| e.into_error())
                .with_context(|| format!("write {}", entry.target.display()))?;
            apply_entry_metadata(&entry.target, &entry.metadata)?;
            self.written.push(entry.path);
        }
        Ok(())
    }

    /// Check the bundle ended exactly after its last entry; returns the files written.
    pub fn finish(mut self) -> Result<Vec<String>> {
        if self.current.is_some() || !self.pending.is_empty() || self.entries_left > 0 {
            bail!("truncated bundle entry");
        }
        if self.entry_metadata.is_none() {
            bail!("not an Implode bundle");
        }
        if let Some(i) = self.matched.iter().position(|m| !m) {
            bail!("bundle entry not found: {}", self.selected[i]);
        }
        Ok(std::mem::take(&mut self.written))
    }
}

pub fn is_bundle(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC) || bytes.starts_with(MAGIC_V2) || bytes.starts_with(MAGIC_V3)
}

pub(crate) fn validate_relative_path(name: &str) -> Result<()> {
    safe_relative_path(name).map(|_| ())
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

/// Refuse to write through any existing symlink below `destination`.
///
/// `safe_relative_path` keeps the archive from naming `..`/absolute paths, but an
/// attacker can pre-create `destination/sub -> /etc`; writing `sub/passwd` would then
/// escape the destination.
fn reject_symlink_components(destination: &Path, relative: &Path) -> Result<()> {
    let mut current = destination.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.file_type().is_symlink() => {
                bail!(
                    "refusing to write through a symbolic link: {}",
                    current.display()
                )
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn v3_bundle(metadata: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_V3);
        out.extend_from_slice(&1u64.to_le_bytes());
        out.extend_from_slice(&3u32.to_le_bytes());
        out.extend_from_slice(b"zip");
        out.push(1);
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(b"a.txt");
        out.extend_from_slice(&4u64.to_le_bytes());
        out.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        out.extend_from_slice(metadata);
        out.extend_from_slice(b"data");
        out
    }

    #[test]
    fn idb3_round_trips_extended_metadata() {
        let metadata = encode_metadata(
            1_577_934_246,
            0o100640,
            b"file comment",
            b"\xfe\xca\x00\x00",
            0o100640 << 16,
            3,
        );
        let contents = parse(&v3_bundle(&metadata)).unwrap();
        assert_eq!(contents.archive_comment, b"zip");
        assert_eq!(contents.entries.len(), 1);
        let entry = &contents.entries[0];
        assert_eq!(entry.path, "a.txt");
        assert_eq!(&entry.metadata.comment, b"file comment");
        assert_eq!(&entry.metadata.extra, b"\xfe\xca\x00\x00");
        assert_eq!(entry.metadata.external_attributes, 0o100640 << 16);
        assert_eq!(entry.metadata.system, 3);
    }

    #[test]
    fn idb2_metadata_without_external_attributes_still_parses() {
        let mut metadata = Vec::new();
        metadata.extend_from_slice(&1_577_934_246i64.to_le_bytes());
        metadata.extend_from_slice(&0o100640u32.to_le_bytes());
        metadata.extend_from_slice(&0u32.to_le_bytes());
        metadata.extend_from_slice(&0u32.to_le_bytes());
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC_V2);
        out.extend_from_slice(&1u64.to_le_bytes());
        out.push(1);
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(b"a.txt");
        out.extend_from_slice(&4u64.to_le_bytes());
        out.extend_from_slice(&(metadata.len() as u32).to_le_bytes());
        out.extend_from_slice(&metadata);
        out.extend_from_slice(b"data");
        let contents = parse(&out).unwrap();
        assert_eq!(contents.entries[0].metadata.unix_mode, 0o100640);
        assert_eq!(contents.entries[0].metadata.external_attributes, 0);
    }

    #[test]
    fn unpacker_handles_any_slicing_and_matches_parse() {
        let meta = encode_metadata(0, 0o644, b"", b"", 0, 0);
        let mut b = Vec::new();
        b.extend_from_slice(MAGIC_V3);
        b.extend_from_slice(&4u64.to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for (kind, name, data) in [
            (0u8, "d", &b""[..]),
            (1, "d/a.txt", b"hello"),
            (1, "d/empty", b""),
            (1, "b.bin", &[7u8; 3000][..]),
        ] {
            b.push(kind);
            b.extend_from_slice(&(name.len() as u32).to_le_bytes());
            b.extend_from_slice(name.as_bytes());
            b.extend_from_slice(&(data.len() as u64).to_le_bytes());
            b.extend_from_slice(&(meta.len() as u32).to_le_bytes());
            b.extend_from_slice(&meta);
            b.extend_from_slice(data);
        }
        for step in [1usize, 3, 7, 64, b.len()] {
            let dir = std::env::temp_dir()
                .join(format!("implode-unpacker-{}-{step}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let mut u = Unpacker::new(&dir, &[], false).unwrap();
            for piece in b.chunks(step) {
                u.feed(piece).unwrap();
            }
            let written = u.finish().unwrap();
            assert_eq!(written, ["d/a.txt", "d/empty", "b.bin"], "step {step}");
            assert_eq!(std::fs::read(dir.join("d/a.txt")).unwrap(), b"hello");
            assert_eq!(std::fs::read(dir.join("d/empty")).unwrap(), b"");
            assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), [7u8; 3000]);
            std::fs::remove_dir_all(&dir).unwrap();
        }
        // Truncation and unsafe paths are errors, not partial successes.
        let dir = std::env::temp_dir().join(format!("implode-unpacker-bad-{}", std::process::id()));
        let mut u = Unpacker::new(&dir, &[], true).unwrap();
        u.feed(&b[..b.len() - 1]).unwrap();
        assert!(u.finish().is_err());
        let mut evil = Vec::new();
        evil.extend_from_slice(MAGIC);
        evil.extend_from_slice(&1u64.to_le_bytes());
        evil.push(1);
        evil.extend_from_slice(&5u32.to_le_bytes());
        evil.extend_from_slice(b"../x1");
        evil.extend_from_slice(&0u64.to_le_bytes());
        let mut u = Unpacker::new(&dir, &[], true).unwrap();
        assert!(u.feed(&evil).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
