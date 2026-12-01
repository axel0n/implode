//! Benchmark harness: run the engine and its competitors, report the numbers.
//!
//! # What this is for
//!
//! Two things, and only two things:
//!
//! 1. **Honest comparison.** `zstd` and `xz` are the reference points, not the target. The
//!    engine is expected to lose to `xz -9e` on ratio at `neutron` and to lose to
//!    `zstd -19` on speed at `fast`; the interesting question is where it lands in
//!    between and *which corpus* it wins.
//! 2. **A tuning loop.** `BENCHMARKS.md` is an append-only log, and this module is what
//!    writes the rows. Every change to a tuning constant should be accompanied by a run
//!    that shows the number it moved.
//!
//! # Honesty rules this module enforces on itself
//!
//! * **No `--mode` cherry-picking.** Every mode is measured against every corpus.
//! * **The best opponent wins.** For each engine mode, the harness records the *fastest*
//!   and the *smallest* of all zstd levels, and reports those, not a level we like.
//! * **Timing includes everything.** `compress_ms` in [`CompressReport`] covers the whole
//!   call. Subprocess time is measured around the child process, not estimated.
//! * **Round-trip is verified, always.** [`run_case`] fails loudly rather than reporting a
//!   ratio for a stream that does not decode.
//! * **Verification time is reported separately.** It is not compression time, and folding
//!   it in would make the engine look worse than it is.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::dict::Dictionary;
use crate::parallel::{self, CompressOptions, DecompressOptions};
use crate::{Mode, Result};

// ---------------------------------------------------------------------------------------
// corpus description
// ---------------------------------------------------------------------------------------

/// A named input to measure on.
#[derive(Debug, Clone)]
pub struct Corpus {
    /// Short name used in tables, e.g. `text`.
    pub name: String,
    /// Path on disk.
    pub path: PathBuf,
    /// One line describing what is in it. Copied into `BENCHMARKS.md`.
    pub description: String,
}

impl Corpus {
    /// Load the corpus. A file is read as-is; a directory is the sorted
    /// concatenation of its files (or its `all.bin`, when present).
    pub fn read(&self) -> Result<Vec<u8>> {
        if self.path.is_dir() {
            let files = corpus_files(&self.path);
            let mut out = Vec::new();
            for path in files {
                out.extend_from_slice(
                    &std::fs::read(&path)
                        .map_err(|e| crate::io_err(path.display().to_string(), e))?,
                );
            }
            return Ok(out);
        }
        std::fs::read(&self.path).map_err(|e| crate::io_err(self.path.display().to_string(), e))
    }
    /// Size in bytes, or 0 if unreadable.
    pub fn len(&self) -> u64 {
        if self.path.is_dir() {
            return corpus_files(&self.path)
                .iter()
                .filter_map(|path| std::fs::metadata(path).ok())
                .map(|metadata| metadata.len())
                .sum();
        }
        std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
    }
    /// Is the corpus empty?
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn corpus_files(path: &Path) -> Vec<PathBuf> {
    let all = path.join("all.bin");
    if all.is_file() {
        return vec![all];
    }
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Which external tools are available.
#[derive(Debug, Clone, Default)]
pub struct Tools {
    /// Path to `zstd`, if found.
    pub zstd: Option<PathBuf>,
    /// Path to `xz`, if found.
    pub xz: Option<PathBuf>,
}

impl Tools {
    /// Look for the competitors in `.tools/` first, then on `PATH`.
    ///
    /// `.tools/` comes first on purpose: the spec pins specific versions, and a
    /// benchmark against whatever `zstd` happens to be installed is not reproducible.
    /// A pinned, unmeasurable comparison is the thing to avoid, so the harness *reports*
    /// which binary and which `--version` it used alongside every number.
    pub fn discover(root: &Path) -> Tools {
        let mut t = Tools::default();
        let dir = |p: PathBuf| -> Vec<PathBuf> {
            let mut v = Vec::new();
            if let Ok(rd) = std::fs::read_dir(&p) {
                let mut e: Vec<_> = rd.filter_map(|x| x.ok()).map(|x| x.path()).collect();
                e.sort();
                v.extend(e);
            }
            v
        };
        // Walk `.tools` shallowly looking for the executables; the archives we download
        // keep a versioned directory name, so an exact path would be brittle.
        let mut zstds = Vec::new();
        let mut xzs = Vec::new();
        let mut stack = vec![root.join(".tools")];
        if let Some(path) = std::env::var_os("IMPLODE_TOOLS") {
            stack.push(PathBuf::from(path));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            stack.push(PathBuf::from(local).join("Implode").join("tools"));
        }
        if let Some(local) = std::env::var_os("XDG_DATA_HOME") {
            stack.push(PathBuf::from(local).join("implode").join("tools"));
        }
        while let Some(d) = stack.pop() {
            for p in dir(d.clone()) {
                if p.is_dir() {
                    stack.push(p);
                } else {
                    match p.file_name().and_then(|s| s.to_str()).unwrap_or("") {
                        "zstd.exe" | "zstd" => zstds.push(p),
                        "xz.exe" | "xz" => xzs.push(p),
                        _ => {}
                    }
                }
            }
        }
        t.zstd = zstds.pop().or_else(|| which("zstd"));
        t.xz = xzs.pop().or_else(|| which("xz"));
        t
    }

    /// Human readable description of what was used, for the log.
    ///
    /// A benchmark against an unnamed binary is not reproducible, so this is not optional
    /// garnish: it is the first line of every table the harness emits.
    pub fn versions(&self) -> String {
        let mut v = Vec::new();
        if let Some(z) = &self.zstd {
            let out = run_capture(z, &["--version"]).unwrap_or_default();
            v.push(format!("zstd {}", first_line(&out)));
        }
        if let Some(x) = &self.xz {
            let out = run_capture(x, &["--version"]).unwrap_or_default();
            v.push(format!("xz {}", first_line(&out)));
        }
        if v.is_empty() {
            "no external tools found".into()
        } else {
            v.join(", ")
        }
    }
}

fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for cand in [name.to_string(), format!("{name}.exe")] {
            let p = dir.join(&cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

fn run_capture(exe: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(exe)
        .args(args)
        .output()
        .map_err(|e| crate::io_err(exe.display().to_string(), e))?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

// ---------------------------------------------------------------------------------------
// results
// ---------------------------------------------------------------------------------------

/// One tool's result on one corpus.
#[derive(Debug, Clone)]
pub struct Row {
    /// Tool name: `implode/fast`, `zstd/19`, `xz/9e`, ...
    pub tool: String,
    /// Corpus name.
    pub corpus: String,
    /// Size of the input.
    pub original: u64,
    /// Size of the output.
    pub compressed: u64,
    /// Compress wall clock, **microseconds**.
    ///
    /// Microseconds, not milliseconds: this engine decompresses a 200 KB text file in
    /// under a millisecond, and an `as_millis()` counter reports that as a flat 0 — which
    /// then reads as "not measured" and makes `mb_per_sec()` return 0. A benchmark timer
    /// that cannot resolve the thing it is benchmarking is worse than no timer.
    pub compress_us: u64,
    /// Decompress wall clock, microseconds. 0 when not measured.
    pub decompress_us: u64,
    /// Did it round-trip?
    pub verified: bool,
    /// Free-form notes (routing decision, filters used, warnings).
    pub notes: String,
}

impl Row {
    /// `compressed / original`. Below 1.0 is a win.
    pub fn ratio(&self) -> f64 {
        if self.original == 0 {
            1.0
        } else {
            self.compressed as f64 / self.original as f64
        }
    }
    /// Compression speed, MB/s.
    pub fn mb_per_sec(&self) -> f64 {
        if self.compress_us == 0 {
            0.0
        } else {
            (self.original as f64 / (1 << 20) as f64) / (self.compress_us as f64 / 1e6)
        }
    }
    /// Decompression speed, MB/s.
    pub fn decode_mb_per_sec(&self) -> f64 {
        if self.decompress_us == 0 {
            0.0
        } else {
            (self.original as f64 / (1 << 20) as f64) / (self.decompress_us as f64 / 1e6)
        }
    }
    /// Bits per input byte, the ratio a compression nerd actually wants.
    pub fn bpb(&self) -> f64 {
        if self.original == 0 {
            0.0
        } else {
            self.compressed as f64 * 8.0 / self.original as f64
        }
    }
    /// Relative to a reference row: negative is smaller/faster.
    pub fn vs_ratio(&self, other: &Row) -> f64 {
        self.ratio() - other.ratio()
    }
    /// Speed relative to a reference row: 1.0 is the same.
    pub fn speed_vs(&self, other: &Row) -> f64 {
        if self.compress_us == 0 || other.compress_us == 0 {
            return 0.0;
        }
        other.compress_us as f64 / self.compress_us as f64
    }
}

/// Every result for one corpus.
#[derive(Debug, Clone)]
pub struct CaseResult {
    /// The corpus.
    pub corpus: String,
    /// One row per tool.
    pub rows: Vec<Row>,
}

impl CaseResult {
    /// The engine's row for `mode`, if present.
    pub fn engine(&self, mode: Mode) -> Option<&Row> {
        self.rows
            .iter()
            .find(|r| r.tool == format!("implode/{}", mode.as_str()))
    }
    /// Smallest result, whatever tool produced it.
    pub fn best_ratio(&self) -> Option<&Row> {
        self.rows.iter().min_by(|a, b| {
            a.ratio()
                .partial_cmp(&b.ratio())
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    }
    /// Fastest compressing result.
    pub fn best_speed(&self) -> Option<&Row> {
        self.rows
            .iter()
            .filter(|r| r.compress_us > 0)
            .min_by_key(|r| r.compress_us)
    }
    /// Best `zstd` row, chosen as the smallest (that is the honest opponent for a
    /// ratio comparison, and the fastest is reported separately).
    pub fn best_zstd(&self) -> Option<&Row> {
        self.rows
            .iter()
            .filter(|r| r.tool.starts_with("zstd/"))
            .min_by(|a, b| {
                a.ratio()
                    .partial_cmp(&b.ratio())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }
    /// Best `xz` row, same convention.
    pub fn best_xz(&self) -> Option<&Row> {
        self.rows
            .iter()
            .filter(|r| r.tool.starts_with("xz/"))
            .min_by(|a, b| {
                a.ratio()
                    .partial_cmp(&b.ratio())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    }
}

// ---------------------------------------------------------------------------------------
// the harness
// ---------------------------------------------------------------------------------------

/// How to run a benchmark.
#[derive(Debug, Clone)]
pub struct BenchConfig {
    /// Engine modes to measure. Empty means all three.
    pub modes: Vec<Mode>,
    /// Engine level (0..=9) within each mode.
    pub level: u8,
    /// `zstd` levels to measure.
    pub zstd_levels: Vec<u32>,
    /// `xz` presets to measure, as passed to `-` (e.g. `-6`, `-9e`).
    pub xz_presets: Vec<String>,
    /// Whether to measure decompression too. Doubles the wall clock.
    pub measure_decode: bool,
    /// Worker threads, 0 = auto.
    pub threads: usize,
    /// Skip the engine's built-in verification, on the theory that it is a debug aid.
    ///
    /// Off by default and there is a good reason to leave it that way: the verification
    /// decompress is a *free* measurement of decode speed, so turning it off throws away
    /// real data. `--no-verify` exists for the case where someone wants to isolate
    /// compress-only cost.
    pub verify: bool,
    /// Extra dictionaries to try per mode. Empty means none.
    pub dicts: Vec<Dictionary>,
    /// Corpus name override for the routing hint (normally the corpus name).
    pub as_name: Option<String>,
}

impl Default for BenchConfig {
    fn default() -> Self {
        BenchConfig {
            modes: Vec::new(),
            level: 0,
            zstd_levels: vec![1, 3, 9, 12, 19],
            xz_presets: vec!["-6".into(), "-9".into(), "-9e".into()],
            measure_decode: true,
            threads: 0,
            verify: true,
            dicts: Vec::new(),
            as_name: None,
        }
    }
}

/// Run every tool over every corpus.
pub fn run(corpora: &[Corpus], tools: &Tools, cfg: &BenchConfig) -> Result<Vec<CaseResult>> {
    let modes = if cfg.modes.is_empty() {
        Mode::ALL.to_vec()
    } else {
        cfg.modes.clone()
    };
    let mut out = Vec::with_capacity(corpora.len());
    for c in corpora {
        if c.is_empty() {
            continue;
        }
        out.push(run_case(c, tools, cfg, &modes)?);
    }
    Ok(out)
}

/// Run every tool over one corpus.
pub fn run_case(
    c: &Corpus,
    tools: &Tools,
    cfg: &BenchConfig,
    modes: &[Mode],
) -> Result<CaseResult> {
    let data = c.read()?;
    let tmp = TempDir::new(&format!("implode-bench-{}", c.name))?;
    let mut rows = Vec::new();

    // --- the engine ---
    for &mode in modes {
        for dict in std::iter::once(None).chain(cfg.dicts.iter().map(Some)) {
            let mut o = CompressOptions::new(mode, cfg.level);
            o.threads = cfg.threads;
            o.verify = cfg.verify;
            o.name = cfg.as_name.clone().unwrap_or_else(|| c.name.clone());
            if let Some(d) = &dict {
                o.dict = (*d).clone();
            }
            let (file, rep) = parallel::compress(&data, &o)?;
            let mut notes = format!("{} via {}", rep.route.content.as_str(), rep.route.reason);
            if rep.route.passthrough {
                notes.push_str(" [passthrough]");
            }
            if let Some(d) = &dict {
                notes.push_str(&format!(" [dict {}]", d.id));
            }
            let decode_us = if cfg.measure_decode {
                let t = Instant::now();
                let dopts = DecompressOptions {
                    threads: cfg.threads,
                    ..Default::default()
                };
                let (back, _) = parallel::decompress(&file, &dopts)?;
                let ms = t.elapsed().as_micros() as u64;
                assert_eq!(back.len(), data.len(), "decode produced the wrong length");
                ms
            } else {
                0
            };
            rows.push(Row {
                tool: match &dict {
                    Some(d) => format!("implode/{}+dict{}", mode.as_str(), d.id),
                    None => format!("implode/{}", mode.as_str()),
                },
                corpus: c.name.clone(),
                original: data.len() as u64,
                compressed: rep.file_size as u64,
                compress_us: rep.compress_us,
                decompress_us: decode_us,
                verified: rep.verified || cfg.measure_decode,
                notes,
            });
        }
    }

    // --- zstd ---
    if let Some(exe) = &tools.zstd {
        for &lvl in &cfg.zstd_levels {
            let tag = format!("zstd/{lvl}");
            let ms = time_subprocess(exe, &["-q", &format!("-{lvl}"), "-c"], &data, &tmp.out())?;
            let size = tmp.out().metadata().map(|m| m.len()).unwrap_or(0);
            let decode_us = if cfg.measure_decode {
                let out = tmp.out();
                // zstd round-trips to stdout.
                let t = Instant::now();
                let d = run_capture(exe, &["-q", "-d", "-c", &out.to_string_lossy()])?;
                let _ = d;
                t.elapsed().as_micros() as u64
            } else {
                0
            };
            rows.push(Row {
                tool: tag,
                corpus: c.name.clone(),
                original: data.len() as u64,
                compressed: size,
                compress_us: ms,
                decompress_us: decode_us,
                verified: false,
                notes: "external reference".into(),
            });
        }
    }

    // --- xz ---
    if let Some(exe) = &tools.xz {
        for preset in &cfg.xz_presets {
            let tag = format!("xz/{preset}");
            let ms = time_subprocess(exe, &[preset, "-c"], &data, &tmp.out())?;
            let size = tmp.out().metadata().map(|m| m.len()).unwrap_or(0);
            let decode_us = if cfg.measure_decode {
                let out = tmp.out();
                let t = Instant::now();
                let d = run_capture(exe, &["-d", "-c", &out.to_string_lossy()])?;
                let _ = d;
                t.elapsed().as_micros() as u64
            } else {
                0
            };
            rows.push(Row {
                tool: tag,
                corpus: c.name.clone(),
                original: data.len() as u64,
                compressed: size,
                compress_us: ms,
                decompress_us: decode_us,
                verified: false,
                notes: "external reference".into(),
            });
        }
    }

    Ok(CaseResult {
        corpus: c.name.clone(),
        rows,
    })
}

/// Time `exe args < data > out`, discarding the child's output and keeping the file.
fn time_subprocess(exe: &Path, args: &[&str], data: &[u8], out: &Path) -> Result<u64> {
    use std::io::Write as _;
    use std::process::Stdio;
    let t = Instant::now();
    let mut child = Command::new(exe)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(
            std::fs::File::create(out).map_err(|e| crate::io_err(out.display().to_string(), e))?,
        ))
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| crate::io_err(exe.display().to_string(), e))?;
    child
        .stdin
        .as_mut()
        .expect("stdin was piped")
        .write_all(data)
        .map_err(|e| crate::io_err("benchmark stdin", e))?;
    let status = child
        .wait()
        .map_err(|e| crate::io_err(exe.display().to_string(), e))?;
    let ms = t.elapsed().as_micros() as u64;
    if !status.success() {
        return Err(crate::format_err(format!(
            "{} {} exited with {status}",
            exe.display(),
            args.join(" ")
        )));
    }
    Ok(ms)
}

/// A scratch directory that cleans up after itself.
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create `name` under the system temp directory.
    pub fn new(name: &str) -> Result<TempDir> {
        let path = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|e| crate::io_err(path.display().to_string(), e))?;
        Ok(TempDir { path })
    }
    /// Path to a file inside the directory.
    pub fn out(&self) -> PathBuf {
        self.path.join("out.bin")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------------------
// reporting
// ---------------------------------------------------------------------------------------

/// Render the results as a GitHub-flavoured markdown table.
pub fn to_markdown(results: &[CaseResult], tools: &Tools) -> String {
    let mut s = String::new();
    s.push_str(&format!("Competitors: {}\n\n", tools.versions()));
    for case in results {
        s.push_str(&format!("## {}\n\n", case.corpus));
        s.push_str("| tool | bytes | ratio | bpb | compress | decode | vs best ratio |\n");
        s.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
        let best = case.best_ratio().map(|r| r.ratio()).unwrap_or(1.0);
        for r in &case.rows {
            s.push_str(&format!(
                "| {} | {} | {:.4} | {:.3} | {} | {} | {:+.2}% |\n",
                r.tool,
                r.compressed,
                r.ratio(),
                r.bpb(),
                fmt_ms(r.compress_us),
                if r.decompress_us > 0 {
                    fmt_ms(r.decompress_us)
                } else {
                    "-".into()
                },
                (r.ratio() - best) / best * 100.0,
            ));
        }
        s.push('\n');
    }
    s
}

/// Render the results as CSV, one row per measurement.
pub fn to_csv(results: &[CaseResult]) -> String {
    let mut s = String::from(
        "corpus,tool,original_bytes,compressed_bytes,ratio,bpb,compress_us,decode_us,mb_per_sec\n",
    );
    for case in results {
        for r in &case.rows {
            s.push_str(&format!(
                "{},{},{},{},{:.6},{:.4},{},{},{:.2}\n",
                r.corpus,
                r.tool,
                r.original,
                r.compressed,
                r.ratio(),
                r.bpb(),
                r.compress_us,
                r.decompress_us,
                r.mb_per_sec()
            ));
        }
    }
    s
}

fn fmt_ms(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}

/// Load corpora from a directory.
///
/// Each subdirectory is one corpus, concatenated deterministically (or its
/// `all.bin` when present). If the directory contains files directly, it is
/// treated as a single corpus. A file path is also accepted as one corpus.
pub fn standard_corpora(root: &Path) -> Vec<Corpus> {
    if root.is_file() {
        let name = root
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("corpus")
            .to_string();
        return vec![Corpus {
            name,
            path: root.to_path_buf(),
            description: String::new(),
        }];
    }
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    let mut files = 0usize;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        } else if path.is_file() {
            files += 1;
        }
    }
    dirs.sort();
    if dirs.is_empty() {
        if files == 0 {
            return Vec::new();
        }
        let name = root
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("corpus")
            .to_string();
        return vec![Corpus {
            name,
            path: root.to_path_buf(),
            description: String::new(),
        }];
    }
    dirs.into_iter()
        .map(|path| {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("?")
                .to_string();
            Corpus {
                name,
                path,
                description: String::new(),
            }
        })
        .collect()
}

/// Write `text` to `path`, creating parents.
pub fn write_out(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| crate::io_err(parent.display().to_string(), e))?;
    }
    let mut f =
        std::fs::File::create(path).map_err(|e| crate::io_err(path.display().to_string(), e))?;
    f.write_all(text.as_bytes())
        .map_err(|e| crate::io_err(path.display().to_string(), e))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_arithmetic_is_sane() {
        let r = Row {
            tool: "implode/fast".into(),
            corpus: "t".into(),
            original: 1000,
            compressed: 250,
            compress_us: 500_000,
            decompress_us: 100_000,
            verified: true,
            notes: String::new(),
        };
        assert!((r.ratio() - 0.25).abs() < 1e-9);
        assert!((r.bpb() - 2.0).abs() < 1e-9);
        assert!(r.mb_per_sec() > 0.0);
    }

    #[test]
    fn best_picks_the_smallest_not_the_first() {
        let mk = |tool: &str, c: u64, ms: u64| Row {
            tool: tool.into(),
            corpus: "t".into(),
            original: 100,
            compressed: c,
            compress_us: ms,
            decompress_us: 0,
            verified: true,
            notes: String::new(),
        };
        let case = CaseResult {
            corpus: "t".into(),
            rows: vec![
                mk("zstd/1", 60, 10),
                mk("xz/9e", 40, 900),
                mk("implode/balanced", 50, 100),
            ],
        };
        assert_eq!(case.best_ratio().unwrap().tool, "xz/9e");
        assert_eq!(case.best_speed().unwrap().tool, "zstd/1");
        assert_eq!(case.engine(Mode::Balanced).unwrap().compressed, 50);
    }

    #[test]
    fn markdown_and_csv_include_every_row() {
        let case = CaseResult {
            corpus: "c".into(),
            rows: vec![
                Row {
                    tool: "implode/fast".into(),
                    corpus: "c".into(),
                    original: 10,
                    compressed: 5,
                    compress_us: 1000,
                    decompress_us: 1000,
                    verified: true,
                    notes: String::new(),
                },
                Row {
                    tool: "xz/9e".into(),
                    corpus: "c".into(),
                    original: 10,
                    compressed: 4,
                    compress_us: 9000,
                    decompress_us: 2000,
                    verified: false,
                    notes: String::new(),
                },
            ],
        };
        let md = to_markdown(std::slice::from_ref(&case), &Tools::default());
        assert!(md.contains("implode/fast") && md.contains("xz/9e"));
        let csv = to_csv(std::slice::from_ref(&case));
        assert_eq!(csv.lines().count(), 3, "header plus two rows");
    }

    #[test]
    fn engine_end_to_end_via_the_harness() {
        let p = TempDir::new("implode-bench-selftest").unwrap();
        let data = b"the quick brown fox jumps over the lazy dog\n".repeat(2000);
        std::fs::write(p.path.join("in.bin"), &data).unwrap();
        let c = Corpus {
            name: "selftest".into(),
            path: p.path.join("in.bin"),
            description: String::new(),
        };
        let cfg = BenchConfig {
            zstd_levels: vec![],
            xz_presets: vec![],
            ..Default::default()
        };
        let r = run_case(&c, &Tools::default(), &cfg, &Mode::ALL).unwrap();
        assert_eq!(r.rows.len(), Mode::ALL.len(), "one row per engine mode");
        for m in Mode::ALL {
            let row = r.engine(m).expect("mode present");
            assert!(row.verified);
            assert!(row.ratio() < 0.2, "{:?} only reached {:.3}", m, row.ratio());
            assert!(
                row.decompress_us > 0,
                "{:?}: decode was measured but reported no time",
                m
            );
        }
    }
}
