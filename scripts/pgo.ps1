# PGO release build for Implode (idea 65).
#
# Usage (PowerShell, from repo root):
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/pgo.ps1
#
# Steps: instrumented build -> train on every corpus x every mode + decode ->
# per-file merge (one corrupt profile must not kill the merge) -> optimized
# build. Ratios are byte-identical by construction (PGO never changes
# semantics); only timings move. Requires the `llvm-tools-preview` component:
#   rustup component add llvm-tools-preview
# Leaves the tree clean: raw profiles live under $env:TEMP, the merged
# profile is committed as `pgo/merged.profdata` so any machine reproduces
# this exact binary with RUSTFLAGS=-Cprofile-use=<that file>.
# NOTE: stays "Continue" (not "Stop") on purpose: cargo and the trained
# binary write progress to stderr, which PowerShell surfaces as error
# records — "Stop" would abort on ordinary chatter. Real failures are
# caught explicitly via $LASTEXITCODE below.
$ErrorActionPreference = "Continue"

$Root = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
Set-Location $Root

$rawDir = Join-Path ([IO.Path]::GetTempPath()) "implode-pgo-raw"
Remove-Item -Recurse -Force $rawDir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $rawDir | Out-Null

$env:CARGO_INCREMENTAL = "0"
$env:RUSTFLAGS = "-Cprofile-generate=$rawDir"
Write-Output "[pgo] instrumented build..."
cargo build --release --workspace 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw "instrumented build failed" }

$bin = Join-Path $Root "target/release/implode.exe"
# Unique profile per process: without LLVM_PROFILE_FILE every training run
# overwrites the same default.profraw and only the last one survives
# (measured: 1 of 16). %p expands to the PID in the runtime.
$env:LLVM_PROFILE_FILE = Join-Path $rawDir "run-%p.profraw"
$train = @(
    @("corpus/text/all.bin", "fast"), @("corpus/text/all.bin", "balanced"), @("corpus/text/all.bin", "neutron"),
    @("corpus/repetitive/all.bin", "fast"), @("corpus/repetitive/all.bin", "balanced"), @("corpus/repetitive/all.bin", "neutron"),
    @("corpus/incompressible/all.bin", "fast"), @("corpus/incompressible/all.bin", "balanced")
)
foreach ($t in $train) {
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "pgo_train.vdx"
    & $bin compress $t[0] -o $tmp -m $t[1] -l 0 --no-verify >$null 2>$null
    if ($LASTEXITCODE -ne 0) { throw ("training compress failed: " + $t[0]) }
    $tmpOut = Join-Path ([IO.Path]::GetTempPath()) "pgo_train.out"
    & $bin decompress $tmp -o $tmpOut >$null 2>$null
    if ($LASTEXITCODE -ne 0) { throw "training decompress failed" }
    Remove-Item $tmp, $tmpOut -ErrorAction SilentlyContinue
}
Remove-Item Env:\LLVM_PROFILE_FILE -ErrorAction SilentlyContinue
Write-Output "[pgo] training done."

$profdata = Get-Command llvm-profdata -ErrorAction SilentlyContinue
if (-not $profdata) {
    $tc = rustc --print sysroot
    $profdata = Join-Path $tc "lib/rustlib/x86_64-pc-windows-msvc/bin/llvm-profdata.exe"
}
$rawFiles = Get-ChildItem -Recurse -Path $rawDir -Include *.profraw -ErrorAction SilentlyContinue
Write-Output ("[pgo] merging {0} raw profiles..." -f $rawFiles.Count)
$mergedDir = Join-Path $Root "pgo"
New-Item -ItemType Directory -Force -Path $mergedDir | Out-Null
$merged = Join-Path $mergedDir "merged.profdata"
$good = @()
foreach ($f in $rawFiles) {
    $one = Join-Path ([IO.Path]::GetTempPath()) ("pgo_one_" + $f.Name + ".profdata")
    & $profdata merge -o $one $f.FullName 2>$null
    if ($LASTEXITCODE -eq 0) { $good += $one } else { Write-Output ("[pgo] skipping corrupt profile: " + $f.Name) }
}
if ($good.Count -eq 0) { throw "no usable profiles" }
& $profdata merge -o $merged $good
Remove-Item $good -ErrorAction SilentlyContinue
Write-Output ("[pgo] merged {0} profiles -> {1} ({2} bytes)" -f $good.Count, $merged, (Get-Item $merged).Length)

$env:RUSTFLAGS = "-Cprofile-use=$merged -Cllvm-args=-pgo-warn-missing-function"
Write-Output "[pgo] optimized build..."
cargo build --release --workspace 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw "optimized build failed" }
$env:RUSTFLAGS = ""
$env:CARGO_INCREMENTAL = ""
Write-Output "[pgo] done. Ratios must be byte-identical; verify with the bench."
