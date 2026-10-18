# Build the pinned bench inputs: the text trio (corpus-pinned/text/) and the per-tier
# slices (corpus-pinned/slices/), each with a sha256 MANIFEST.
#
# The bench itself never reads corpus/ or %TEMP%; it reads corpus-pinned/ only, and every
# byte it reads is sha256-pinned in a manifest next to it. This script is the one place that
# is allowed to look further afield, and it records what it found.
#
# Sources of the text trio (same recipes as scripts/curve.ps1, so T2 cells stay comparable
# with SCORECARD.md):
#   sourcetree.tar    tar -cf ... -C implode-core src -C implode-cli src   (working tree!)
#   dictsrctext.bin   concatenation of corpus/_dictsrc/text/*.rs sorted by name
#   enwik8-10m.bin    first 10,000,000 bytes of corpus/enwik8/all.bin
# The tarball is a snapshot of the working tree at generation time: tar records file mtimes,
# so it is NOT reproducible from git. Copy it to any machine, or regenerate deliberately and
# accept that cells measured before/after are not byte-comparable.
#
# Usage:
#   powershell -File scripts/make_slices.ps1 [-Force] [-T1Mb 8]
param([switch]$Force, [int]$T1Mb = 8)

$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$Tiers = & (Join-Path $PSScriptRoot "bench_corpus.ps1")
$Struct = Join-Path $Repo "corpus-pinned\structured"
$TextDir = Join-Path $Repo "corpus-pinned\text"
$SliceDir = Join-Path $Repo "corpus-pinned\slices"

function Sha([string]$p) { return (Get-FileHash $p -Algorithm SHA256).Hash.ToLower() }

function Write-Utf8([string]$path, [string]$text) {
  [System.IO.File]::WriteAllText($path, $text, (New-Object System.Text.UTF8Encoding($false)))
}

# ---- 1. verify the structured corpus (never trust it, it is third-party data) ----
$structRows = @()
foreach ($line in (Get-Content (Join-Path $Struct "MANIFEST"))) {
  if ($line.StartsWith("#") -or $line.Trim() -eq "") { continue }
  $p = $line -split "`t"
  if ($p.Count -lt 7) { throw "bad manifest line: $line" }
  $full = Join-Path $Struct ($p[1] -replace '/', '\')
  if (-not (Test-Path $full)) { throw "missing structured corpus file: $full (run scripts/fetch_corpus.ps1)" }
  $got = Sha $full
  if ($got -ne $p[2]) { throw "MANIFEST MISMATCH: $($p[1]) ($got != $($p[2]))" }
  $structRows += [pscustomobject]@{ name = $p[1]; split = $p[0]; path = $full; bytes = (Get-Item $full).Length }
}
Write-Host ("structured corpus: {0} files verified" -f $structRows.Count)

# ---- 2. the text trio ----
New-Item -ItemType Directory -Force $TextDir | Out-Null
$tar = Join-Path $TextDir "sourcetree.tar"
$dsrc = Join-Path $TextDir "dictsrctext.bin"
$en10 = Join-Path $TextDir "enwik8-10m.bin"
$genNote = @()

if ($Force -or -not (Test-Path $tar)) {
  & tar.exe -cf $tar -C (Join-Path $Repo "implode-core") src -C (Join-Path $Repo "implode-cli") src
  if ($LASTEXITCODE -ne 0) { throw "tar failed" }
  $genNote += ("sourcetree.tar built at {0} (tar -cf -C implode-core src -C implode-cli src)" -f (Get-Date -Format "yyyy-MM-dd"))
}
if ($Force -or -not (Test-Path $dsrc)) {
  $ms = New-Object System.IO.MemoryStream
  foreach ($f in (Get-ChildItem (Join-Path $Repo "corpus/_dictsrc/text") -File -Filter *.rs | Sort-Object Name)) {
    $b = [System.IO.File]::ReadAllBytes($f.FullName); $ms.Write($b, 0, $b.Length)
  }
  [System.IO.File]::WriteAllBytes($dsrc, $ms.ToArray())
  $genNote += "dictsrctext.bin = concatenation of corpus/_dictsrc/text/*.rs (sorted by name)"
}
if ($Force -or -not (Test-Path $en10)) {
  $b = [System.IO.File]::ReadAllBytes((Join-Path $Repo "corpus/enwik8/all.bin"))
  $o = [System.IO.File]::Create($en10)
  try { $o.Write($b, 0, 10 * 1000 * 1000) } finally { $o.Close() }
  $genNote += "enwik8-10m.bin = first 10,000,000 bytes of corpus/enwik8/all.bin"
}

$textRows = @()
foreach ($n in @("sourcetree.tar", "dictsrctext.bin", "enwik8-10m.bin")) {
  $p = Join-Path $TextDir $n
  $textRows += [pscustomobject]@{ name = ("text/" + $n); path = $p; bytes = (Get-Item $p).Length; sha = (Sha $p) }
}
$lines = @("# Generated text trio for the benchmark (see scripts/make_slices.ps1).")
$lines += "# Columns: name <TAB> sha256 <TAB> bytes <TAB> recipe"
$lines += "# NOTE: sourcetree.tar snapshots a *working tree* (tar stores mtimes), so it is not"
$lines += "# reproducible from a commit. Keep the pin: regenerating it silently makes old cells"
$lines += "# incomparable. The copy in this repo is the one SCORECARD.md v0.2.0 was measured on."
$lines += "# Git commit at generation: $(git -C $Repo rev-parse HEAD)"
foreach ($g in $genNote) { $lines += ("# regenerated: " + $g) }
foreach ($r in $textRows) {
  $recipe = switch ($r.name) {
    "text/sourcetree.tar" { "tar -cf -C implode-core src -C implode-cli src (frozen snapshot; mtimes not reproducible from git)" }
    "text/dictsrctext.bin" { "concat of corpus/_dictsrc/text/*.rs sorted by name" }
    default { "first 10000000 bytes of corpus/enwik8/all.bin" }
  }
  $lines += ("{0}`t{1}`t{2}`t{3}" -f $r.name, $r.sha, $r.bytes, $recipe)
}
Write-Utf8 (Join-Path $TextDir "MANIFEST") (($lines -join "`r`n") + "`r`n")
Write-Host ("text trio: {0} files -> corpus-pinned/text" -f $textRows.Count)

# ---- 3. per-tier slices ----
$allByName = @{}
foreach ($r in $structRows) { $allByName[$r.name] = $r.path }
foreach ($r in $textRows) { $allByName[$r.name] = $r.path }

$sliceLines = @("# Pinned bench slices (see scripts/make_slices.ps1).")
$sliceLines += "# Columns: tier <TAB> name <TAB> sha256 <TAB> bytes <TAB> source_bytes <TAB> source_sha256"
$sliceLines += "# A slice is the first min(slice_bytes, source_bytes) bytes of the source file."
$sliceLines += "# Generated from git commit $(git -C $Repo rev-parse HEAD) on $(Get-Date -Format 'yyyy-MM-dd')."
$summary = @()

foreach ($tier in @("T0", "T1")) {
  $mb = if ($tier -eq "T1") { $T1Mb } else { $Tiers[$tier].slice_mb }
  $want = $mb * 1MB
  $dir = Join-Path $SliceDir $tier.ToLower()
  New-Item -ItemType Directory -Force $dir | Out-Null
  Get-ChildItem $dir -File -ErrorAction SilentlyContinue | Remove-Item -Force
  foreach ($name in $Tiers[$tier].files) {
    if (-not $allByName.ContainsKey($name)) { throw "tier $tier names unknown file '$name'" }
    $src = $allByName[$name]
    $flat = ($name -replace '/', '__')
    $dst = Join-Path $dir $flat
    $n = [Math]::Min($want, (Get-Item $src).Length)
    $in = [System.IO.File]::OpenRead($src)
    $out = [System.IO.File]::Create($dst)
    try {
      $buf = New-Object byte[] (1MB)
      $left = $n
      while ($left -gt 0) {
        $want2 = [Math]::Min($buf.Length, $left)
        $got = $in.Read($buf, 0, $want2)
        if ($got -le 0) { break }
        $out.Write($buf, 0, $got)
        $left -= $got
      }
    } finally { $in.Close(); $out.Close() }
    $sha = Sha $dst
    $sliceLines += ("{0}`t{1}`t{2}`t{3}`t{4}`t{5}" -f $tier, $name, $sha, (Get-Item $dst).Length, (Get-Item $src).Length, (Sha $src))
    $summary += [pscustomobject]@{ tier = $tier; file = $name; bytes = (Get-Item $dst).Length; sliced = ((Get-Item $src).Length -gt $n) }
  }
}
Write-Utf8 (Join-Path $SliceDir "MANIFEST") (($sliceLines -join "`r`n") + "`r`n")
Write-Host ""
Write-Host ("{0,-4} {1,-32} {2,10}  {3}" -f "tier", "file", "bytes", "note")
foreach ($r in $summary) {
  Write-Host ("{0,-4} {1,-32} {2,10}  {3}" -f $r.tier, $r.file, $r.bytes, $(if ($r.sliced) { "prefix" } else { "whole file" }))
}
Write-Host ""
Write-Host "manifests: corpus-pinned/slices/MANIFEST, corpus-pinned/text/MANIFEST"
Write-Host "NOTE: T1 slices are $T1Mb MiB; a slice <= 4 MiB (PARALLEL_THRESHOLD) never chunks."
Write-Host DONE
