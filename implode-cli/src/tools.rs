//! Check and fetch the external benchmark tools.
//!
//! zstd is downloaded as a pinned Windows release. WinRAR is proprietary
//! software, so the command downloads its official installer and leaves the
//! installation choice to the user.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use clap::Args;

const ZSTD_URL: &str =
    "https://github.com/facebook/zstd/releases/download/v1.5.7/zstd-v1.5.7-win64.zip";
const ZSTD_SHA256: &str = "acb4e8111511749dc7a3ebedca9b04190e37a17afeb73f55d4425dbf0b90fad9";
const WINRAR_URL: &str = "https://www.win-rar.com/fileadmin/winrar-versions/winrar-x64-711.exe";
const WINRAR_SHA256: &str = "9a266e4fcc51599d067973e962a077972339cd5cdf97ba2b6b8f8da93697905c";

#[derive(Args)]
pub struct ToolsArgs {
    /// Download missing tools into %LOCALAPPDATA%\Implode\tools.
    #[arg(long)]
    pub download: bool,
    /// Print the detected paths and versions (this is also the default view).
    #[arg(long)]
    pub verify: bool,
}

pub fn run(args: ToolsArgs) -> Result<()> {
    let root = tools_root();
    std::fs::create_dir_all(&root).ok();

    if args.download {
        if discover_zstd().is_none() {
            download_zstd(&root)?;
        } else {
            println!("zstd: already installed");
        }
        if discover_rar().is_none() {
            download_winrar(&root)?;
        } else {
            println!("WinRAR: already installed");
        }
    }

    println!("IMPLODE // TOOLS");
    println!(" tools directory  {}", root.display());
    println!();

    let zstd = discover_zstd();
    match &zstd {
        Some(path) => println!(
            " zstd             ok  {}\n                       {}",
            path.display(),
            version_of(path, &["--version"])
        ),
        None => println!(" zstd             missing"),
    }

    let rar = discover_rar();
    match &rar {
        Some(path) => println!(
            " WinRAR           ok  {}\n                       {}",
            path.display(),
            version_of(path, &["-?"])
        ),
        None => println!(" WinRAR           missing"),
    }

    match discover_7z() {
        Some(path) => println!(
            " 7-Zip            ok  {}\n                       {}",
            path.display(),
            version_of(&path, &[])
        ),
        None => println!(" 7-Zip            missing (optional; needed for .7z import)"),
    }

    if args.download {
        if zstd.is_none() || rar.is_none() {
            println!(
                "\nSome tools are still missing. For WinRAR, run the downloaded installer once:"
            );
            println!("  {}", root.join("winrar-x64-711.exe").display());
        }
    } else if zstd.is_none() || rar.is_none() {
        println!("\nRun `implode tools --download` to fetch missing tools.");
    }
    if args.verify && (zstd.is_none() || rar.is_none()) {
        bail!("one or more benchmark tools are missing");
    }
    Ok(())
}

fn tools_root() -> PathBuf {
    if let Some(path) = std::env::var_os("IMPLODE_TOOLS") {
        return PathBuf::from(path);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local).join("Implode").join("tools");
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(".tools")
}

pub fn discover_zstd() -> Option<PathBuf> {
    let root = tools_root();
    let mut roots = vec![root];
    if let Ok(current) = std::env::current_dir() {
        roots.push(current.join(".tools"));
    }
    if let Some(path) = std::env::var_os("IMPLODE_TOOLS") {
        roots.push(PathBuf::from(path));
    }
    for root in roots {
        if let Some(path) = find_file(&root, "zstd.exe") {
            return Some(path);
        }
    }
    find_on_path("zstd.exe")
}

pub fn discover_7z() -> Option<PathBuf> {
    let mut roots = vec![
        PathBuf::from(r"C:\Program Files\7-Zip"),
        PathBuf::from(r"C:\Program Files (x86)\7-Zip"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs").join("7-Zip"));
    }
    for root in roots {
        let candidate = root.join("7z.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    find_on_path("7z.exe").or_else(|| find_on_path("7za.exe"))
}

pub fn discover_rar() -> Option<PathBuf> {
    let mut roots = vec![
        PathBuf::from(r"C:\Program Files\WinRAR"),
        PathBuf::from(r"C:\Program Files (x86)\WinRAR"),
    ];
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Implode").join("tools"));
    }
    for root in roots {
        let candidate = root.join("Rar.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    find_on_path("Rar.exe")
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_file(root: &Path, needle: &str) -> Option<PathBuf> {
    if !root.is_dir() {
        return None;
    }
    for entry in walkdir::WalkDir::new(root).max_depth(5).follow_links(false) {
        let entry = entry.ok()?;
        if entry.file_type().is_file()
            && entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(needle)
        {
            return Some(entry.into_path());
        }
    }
    None
}

fn version_of(path: &Path, args: &[&str]) -> String {
    match Command::new(path).args(args).output() {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            let line = text
                .lines()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("")
                .trim();
            if line.is_empty() {
                "version check ran".into()
            } else {
                line.to_string()
            }
        }
        Err(error) => format!("could not run: {error}"),
    }
}

fn download_zstd(root: &Path) -> Result<()> {
    let archive = root.join("zstd-v1.5.7-win64.zip");
    let destination = root.join("zstd");
    std::fs::create_dir_all(&destination)?;
    println!("zstd: downloading {}", ZSTD_URL);
    download(ZSTD_URL, &archive)?;
    verify_sha256(&archive, ZSTD_SHA256)?;
    extract_zip(&archive, &destination)?;
    if discover_zstd().is_none() {
        bail!(
            "downloaded zstd but could not find zstd.exe under {}",
            destination.display()
        );
    }
    println!("zstd: installed under {}", destination.display());
    Ok(())
}

fn download_winrar(root: &Path) -> Result<()> {
    let installer = root.join("winrar-x64-711.exe");
    println!("WinRAR: downloading {}", WINRAR_URL);
    download(WINRAR_URL, &installer)?;
    verify_sha256(&installer, WINRAR_SHA256)?;
    println!("WinRAR: installer saved to {}", installer.display());
    println!("WinRAR: run the installer once to make Rar.exe available");
    Ok(())
}

fn verify_sha256(path: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 << 10];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let got: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    if got != expected {
        bail!(
            "checksum mismatch for {}: expected {expected}, got {got}",
            path.display()
        );
    }
    Ok(())
}

fn download(url: &str, destination: &Path) -> Result<()> {
    let status = Command::new("curl.exe")
        .args(["-L", "--fail", "--silent", "--show-error", "-o"])
        .arg(destination)
        .arg(url)
        .status();
    let ok = matches!(status, Ok(status) if status.success());
    if !ok {
        let script = format!(
            "$ErrorActionPreference='Stop'; Invoke-WebRequest -Uri '{}' -OutFile '{}'",
            url.replace('\'', "''"),
            destination.display().to_string().replace('\'', "''")
        );
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .status()
            .context("download with curl and PowerShell both failed")?;
        if !status.success() {
            bail!("download failed: {url}");
        }
    }
    if !destination.is_file() || std::fs::metadata(destination)?.len() == 0 {
        bail!("download produced no file: {}", destination.display());
    }
    Ok(())
}

fn extract_zip(archive: &Path, destination: &Path) -> Result<()> {
    let status = Command::new("tar.exe")
        .args(["-xf"])
        .arg(archive)
        .arg("-C")
        .arg(destination)
        .status();
    let ok = matches!(status, Ok(status) if status.success());
    if !ok {
        let script = format!(
            "$ErrorActionPreference='Stop'; Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
            archive.display().to_string().replace('\'', "''"),
            destination.display().to_string().replace('\'', "''")
        );
        let status = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .status()
            .context("extract with tar and PowerShell both failed")?;
        if !status.success() {
            bail!("could not extract {}", archive.display());
        }
    }
    Ok(())
}
