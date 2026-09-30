# Implode agent bootstrap — build, verify, and benchmark on a fresh clone.
# Usage: pwsh -File scripts/bootstrap.ps1   (or: powershell -File scripts/bootstrap.ps1)
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    Write-Error "Rust/cargo not found. Install from https://rustup.rs and re-run."
    exit 1
}

Write-Host "== build =="
cargo build --release --workspace
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "== tests (must be green before any work) =="
cargo test --workspace --release
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

Write-Host "== competitor tools =="
foreach ($t in @("zstd", "xz")) {
    $cmd = Get-Command $t -ErrorAction SilentlyContinue
    if ($cmd) { Write-Host "  found: $t ($($cmd.Source))" }
    elseif (Test-Path ".tools/$t/$t.exe") { Write-Host "  found: .tools/$t/$t.exe" }
    else { Write-Host "  MISSING (optional): $t - install for competitor comparison (winget/scoop)" }
}

Write-Host "== bench =="
& ./target/release/implode.exe bench --corpus . --modes fast --modes balanced --modes neutron --level 0

Write-Host ""
Write-Host "Done. Read prompt.md section 0 (HANDOFF) and resume the top lever in section 5."