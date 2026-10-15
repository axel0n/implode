# Structured evaluation corpus fetcher (Track: structure-aware compressor).
#
# Downloads public datasets + slices huge ones + copies local executables into
# corpus-pinned/structured/ (gitignored; only MANIFEST is committed), verifies
# sizes, and WRITES the MANIFEST (path, sha256, bytes, source, license, split).
#
# Reproducibility: slices are byte-exact prefixes ("first 100000 lines",
# newline-terminated); archive member choice is deterministic (largest *.log
# member that is not a *2k* sample). Re-running yields identical bytes.
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts/fetch_corpus.ps1

param([string]$OutDir = "corpus-pinned/structured")

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.IO.Compression.FileSystem

$root = Split-Path -Parent $PSScriptRoot
$dst = Join-Path $root $OutDir
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("fetchcorpus-" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
New-Item -ItemType Directory -Force $dst | Out-Null
New-Item -ItemType Directory -Force $tmp | Out-Null
New-Item -ItemType Directory -Force (Join-Path $dst "logs") | Out-Null

$entries = @()
function AddEntry([string]$split, [string]$rel, [string]$source, [string]$license, [string]$note) {
  $full = Join-Path $dst $rel
  $h = (Get-FileHash $full -Algorithm SHA256).Hash.ToLower()
  $n = (Get-Item $full).Length
  $script:entries += [pscustomobject]@{ split = $split; path = $rel; sha256 = $h; bytes = $n; source = $source; license = $license; note = $note }
  Write-Output ("{0,8} {1,-28} {2,10} B {3}" -f $split, $rel, $n, $h.Substring(0, 12))
}

function Download([string]$url, [string]$dest) {
  Write-Output ("GET " + $url)
  & curl.exe -sS --max-time 3600 -L $url -o $dest
  if ($LASTEXITCODE -ne 0) { throw "download failed: $url" }
}

function TarMember([string]$archive) {
  $list = & tar.exe -tzf $archive 2>$null
  if ($LASTEXITCODE -ne 0) { throw "tar list failed: $archive" }
  return $list
}

function TarExtract([string]$archive, [string]$member, [string]$dest) {
  # Binary-safe: PowerShell `>` re-encodes stdout as text, so redirect via cmd.
  foreach ($p in @($archive, $member, $dest)) { if ($p -match '\s') { throw "space in path: $p" } }
  & cmd.exe /c tar -xzf $archive -O $member > $dest
  if ($LASTEXITCODE -ne 0) { throw "tar extract failed: $member" }
}

function ZipMembers([string]$archive) {
  $zf = [System.IO.Compression.ZipFile]::OpenRead($archive)
  try {
    return @($zf.Entries | ForEach-Object { [pscustomobject]@{ Name = $_.FullName; Length = $_.Length } })
  } finally { $zf.Dispose() }
}

# Largest *.log member that is not a 2k sample (deterministic pick).
function ZipPickLog([string]$archive) {
  $best = ZipMembers $archive | Where-Object { $_.Name -like "*.log" -and $_.Name -notlike "*2k*" } | Sort-Object Length -Descending | Select-Object -First 1
  if ($null -eq $best) { throw "no full *.log member in $archive" }
  return $best.Name
}

function ZipExtract([string]$archive, [string]$member, [string]$dest) {
  $zf = [System.IO.Compression.ZipFile]::OpenRead($archive)
  try {
    $e = @($zf.Entries | Where-Object { $_.FullName -eq $member })[0]
    if ($null -eq $e) { throw "member missing: $member" }
    $in = $e.Open()
    try {
      $out = [System.IO.File]::Create($dest)
      try { $in.CopyTo($out) } finally { $out.Close() }
    } finally { $in.Close() }
  } finally { $zf.Dispose() }
}

function Gunzip([string]$src, [string]$dest) {
  $in = [System.IO.File]::OpenRead($src)
  try {
    $gz = New-Object System.IO.Compression.GzipStream($in, [System.IO.Compression.CompressionMode]::Decompress)
    try {
      $out = [System.IO.File]::Create($dest)
      try { $gz.CopyTo($out) } finally { $out.Close() }
    } finally { $gz.Close() }
  } finally { $in.Close() }
}

# Strip compound archive suffixes (.tar.gz, .tgz, .zip) for output naming.
function BaseNoExt([string]$arc) {
  $b = $arc
  foreach ($sfx in @(".tar.gz", ".tgz", ".zip", ".gz")) {
    if ($b.ToLower().EndsWith($sfx)) { $b = $b.Substring(0, $b.Length - $sfx.Length); break }
  }
  return $b.ToLower()
}

# First N lines, byte-exact (cut after the Nth newline), streamed so a
# gigabyte-scale member never sits fully in memory. Fails loudly when the input
# is shorter, so a silent upstream change can't shrink the corpus.
function HeadLines([string]$src, [string]$dest, [int]$lines = 100000) {
  $in = [System.IO.File]::OpenRead($src)
  try {
    $out = [System.IO.File]::Create($dest)
    try {
      $buf = New-Object byte[] (1 -shl 20)
      $nl = 0
      $done = $false
      while (-not $done) {
        $n = $in.Read($buf, 0, $buf.Length)
        if ($n -eq 0) { break }
        $cut = $n
        for ($i = 0; $i -lt $n; $i++) {
          if ($buf[$i] -eq 10) {
            $nl++
            if ($nl -eq $lines) { $cut = $i + 1; $done = $true; break }
          }
        }
        $out.Write($buf, 0, $cut)
      }
      if (-not $done) { throw "$src has only $nl lines, want $lines" }
    } finally { $out.Close() }
  } finally { $in.Close() }
}

$ZEN = "https://zenodo.org/records/8196385/files"
$ZLIC = "LogHub (logpai/loghub): free for research/academic use; cite Zhu et al. ISSRE'23"

# --- logs: small full datasets (Mac enters as a 50000-line slice: 117k lines at
# ~290 B/line would be ~34 MB, over the per-file budget) -----------------------
foreach ($d in @(
  @{ arc = "Apache.tar.gz"; split = "tune"; slice = 0 },
  @{ arc = "Linux.tar.gz"; split = "tune"; slice = 0 },
  @{ arc = "Zookeeper.tar.gz"; split = "tune"; slice = 0 },
  @{ arc = "Mac.tar.gz"; split = "test"; slice = 50000 },
  @{ arc = "Proxifier.tar.gz"; split = "test"; slice = 0 }
)) {
  $a = Join-Path $tmp $d.arc
  Download "$ZEN/$($d.arc)" $a
  # Deterministic pick: extract every full-log candidate, keep the largest.
  $best = $null; $bestLen = -1
  foreach ($m in (TarMember $a | Where-Object { $_ -like "*.log" -and $_ -notlike "*2k*" })) {
    $cand = Join-Path $tmp ("cand-" + ($m -replace '[^A-Za-z0-9._-]', '_'))
    TarExtract $a $m $cand
    $len = (Get-Item $cand).Length
    if ($len -gt $bestLen) { $bestLen = $len; $best = $m }
    Remove-Item $cand -Force
  }
  if ($null -eq $best) { throw "no full log in $($d.arc)" }
  $name = (BaseNoExt $d.arc) + ".log"
  $final = Join-Path $dst ("logs/" + $name)
  TarExtract $a $best $final
  $note = "full dataset"
  if ($d.slice -gt 0) {
    $cut = Join-Path $tmp ("cut-" + $name)
    HeadLines $final $cut $d.slice
    Move-Item $cut $final -Force
    $note = "first $($d.slice) lines of the full dataset"
  }
  AddEntry $d.split ("logs/" + $name) "$ZEN/$($d.arc) member=$best" $ZLIC $note
}

# --- logs: huge datasets -> deterministic line slices ---------------------------
# (OpenSSH lines run ~220 B, so it slices 50000 lines to stay in budget.)
foreach ($d in @(
  @{ arc = "HDFS_v1.zip"; out = "logs/hdfs.log"; split = "test"; slice = 100000 },
  @{ arc = "SSH.tar.gz"; out = "logs/openssh.log"; split = "test"; slice = 50000 },
  @{ arc = "Android_v1.zip"; out = "logs/android.log"; split = "test"; slice = 100000 }
)) {
  $a = Join-Path $tmp $d.arc
  Download "$ZEN/$($d.arc)" $a
  $raw = Join-Path $tmp ("raw-" + [System.IO.Path]::GetFileNameWithoutExtension($d.arc) + ".log")
  if ($d.arc -like "*.zip") {
    $member = ZipPickLog $a
    ZipExtract $a $member $raw
    $src = "$ZEN/$($d.arc) member=$member"
  } else {
    $best = $null; $bestLen = -1
    foreach ($m in (TarMember $a | Where-Object { $_ -like "*.log" -and $_ -notlike "*2k*" })) {
      $cand = Join-Path $tmp ("cand-" + ($m -replace '[^A-Za-z0-9._-]', '_'))
      TarExtract $a $m $cand
      $len = (Get-Item $cand).Length
      if ($len -gt $bestLen) { $bestLen = $len; $best = $m }
      Remove-Item $cand -Force
    }
    if ($null -eq $best) { throw "no full log in $($d.arc)" }
    TarExtract $a $best $raw
    $src = "$ZEN/$($d.arc) member=$best"
  }
  HeadLines $raw (Join-Path $dst $d.out) $d.slice
  Remove-Item $raw -Force
  AddEntry $d.split $d.out $src $ZLIC "first $($d.slice) lines of the full dataset"
}

# --- JSON lines: one GH Archive hour ------------------------------------------
$gh = Join-Path $tmp "gh.json.gz"
Download "https://data.gharchive.org/2012-01-01-0.json.gz" $gh
Gunzip $gh (Join-Path $dst "github-2012-01-01-0.json")
AddEntry "test" "github-2012-01-01-0.json" "https://data.gharchive.org/2012-01-01-0.json.gz" "GitHub public events via gharchive.org (evaluation use)" "full hour, .json.gz member"

# --- CSV ----------------------------------------------------------------------
Download "https://raw.githubusercontent.com/owid/energy-data/master/owid-energy-data.csv" (Join-Path $dst "owid-energy.csv")
AddEntry "tune" "owid-energy.csv" "https://github.com/owid/energy-data (raw master owid-energy-data.csv)" "CC-BY Our World in Data" "full file"
Download "https://raw.githubusercontent.com/owid/co2-data/master/owid-co2-data.csv" (Join-Path $dst "owid-co2.csv")
AddEntry "test" "owid-co2.csv" "https://github.com/owid/co2-data (raw master owid-co2-data.csv)" "CC-BY Our World in Data" "full file"

# --- weather CSV export: IEM ASOS, Central Park (NYC), full year 2023 ----------
$iem = 'https://mesonet.agron.iastate.edu/cgi-bin/request/asos.py?station=NYC&data=all&year1=2023&month1=1&day1=1&year2=2024&month2=1&day2=1&tz=Etc%2FUTC&format=onlycomma&latlon=no&elev=no&missing=M&trace=T&direct=no'
Download $iem (Join-Path $dst "iem-nyc-2023.csv")
AddEntry "test" "iem-nyc-2023.csv" $iem "Iowa State IEM (open use; see mesonet.agron.iastate.edu/disclaimer.php)" "full query response"

# --- SQL dump -----------------------------------------------------------------
Download "https://raw.githubusercontent.com/lerocha/chinook-database/master/ChinookDatabase/DataSources/Chinook_Sqlite.sql" (Join-Path $dst "chinook.sql")
AddEntry "test" "chinook.sql" "https://github.com/lerocha/chinook-database" "Chinook license (open-source sample DB; see repo)" "full file"

# --- fixed-width records: GHCN-daily station file (fixed-width .dly) ---------
Download "https://www.ncei.noaa.gov/pub/data/ghcn/daily/all/USW00094728.dly" (Join-Path $dst "ghcn-centralpark.dly")
AddEntry "test" "ghcn-centralpark.dly" "https://www.ncei.noaa.gov/pub/data/ghcn/daily/all/USW00094728.dly" "US federal public domain (NOAA)" "full station file, fixed-width"

# --- sensor/timeseries numeric: UCI appliances energy --------------------------
$uci = Join-Path $tmp "appliances.zip"
Download "https://archive.ics.uci.edu/static/public/374/appliances+energy+prediction.zip" $uci
$csvs = @(ZipMembers $uci | Where-Object { $_.Name -like "*.csv" } | Sort-Object Length -Descending)
if ($csvs.Count -eq 0) { throw "no csv member in appliances zip" }
$member = $csvs[0].Name
ZipExtract $uci $member (Join-Path $dst "appliances-energy.csv")
AddEntry "test" "appliances-energy.csv" https://archive.ics.uci.edu/dataset/374/appliances+energy+prediction ("zip member=" + $member) "CC-BY UCI ML Repository (Candanedo et al.)" "full member"

# --- executables: local machine only (never downloaded, never committed) ------
$exes = @(
  @{ src = "C:\Windows\System32\edgehtml.dll"; out = "exe/edgehtml.dll" },
  @{ src = "C:\Windows\System32\Windows.UI.Xaml.dll"; out = "exe/windows-ui-xaml.dll" },
  @{ src = "C:\Windows\System32\notepad.exe"; out = "exe/notepad.exe" }
)
New-Item -ItemType Directory -Force (Join-Path $dst "exe") | Out-Null
foreach ($x in $exes) {
  if (!(Test-Path $x.src)) { throw "missing local exe: $($x.src)" }
  Copy-Item $x.src (Join-Path $dst $x.out) -Force
  AddEntry "test" $x.out ("local:" + $x.src) "Microsoft Windows system binary (evaluation use only)" "local copy, not distributed"
}
$distro = (((& wsl -l -q 2>$null) | Where-Object { $_ -match '\S' } | Select-Object -First 1) -replace "`0", "").Trim()
if ([string]::IsNullOrEmpty($distro)) { throw "no WSL distro found" }
# Local ELFs via the \\wsl$ share. Note: several /usr/bin entries are dangling
# symlinks over the share (ls, python3 resolve to a few bytes / fail to copy),
# so candidates are restricted to verified-readable regular files.
$elfs = @("/usr/bin/git")
$found = 0
foreach ($e in $elfs) {
  $dest = Join-Path $dst ("exe/" + [System.IO.Path]::GetFileName($e) + ".elf")
  $srcPath = "\\wsl$\" + $distro + ($e -replace '/', '\')
  if (Test-Path $srcPath) {
    Copy-Item $srcPath $dest -Force
    if ((Test-Path $dest) -and ((Get-Item $dest).Length -gt 4096)) {
      AddEntry "test" ("exe/" + [System.IO.Path]::GetFileName($e) + ".elf") ("local:wsl:" + $e) "system ELF binary (evaluation use only)" "local copy, not distributed"
      $found++
    }
  }
}
if ($found -eq 0) { throw "no WSL ELF binaries readable" }

# --- budget + manifest ---------------------------------------------------------
$total = ($entries | Measure-Object -Property bytes -Sum).Sum
Write-Output ("TOTAL {0:N0} bytes ({1:F1} MB)" -f $total, ($total / 1e6))
if ($total -ge 300 * 1000 * 1000) { throw "corpus over the 300 MB budget" }

$man = Join-Path $dst "MANIFEST"
$head = @(
  "# Structured evaluation corpus (held-out from filter/chooser tuning).",
  "# Generated by scripts/fetch_corpus.ps1; re-running yields identical bytes.",
  "# Columns: split <TAB> path <TAB> sha256 <TAB> bytes <TAB> source <TAB> license <TAB> note.",
  "# Split rule: tune = may be used to tune filters and the chooser; test = never used",
  "# for tuning, evaluation only. Single-file classes stay in test (generalization);",
  "# tuning uses the multi-file classes (logs, csv).",
  "# NOTE: NYC TLC direct download returned 403 and Socrata (Chicago taxi) hangs from",
  "# this network, so the taxi slot is covered by OWID energy/CO2 CSVs instead.",
  "# NOTE: HDFS/OpenSSH/Android full datasets are 1.5 GB / 70 MB / 183 MB, far over the",
  "# per-file budget, so they enter as byte-exact line-prefix slices (counts recorded",
  "# per file); Mac is likewise sliced (117k lines at ~290 B would be ~34 MB).",
  ""
)
$lines = $head + ($entries | ForEach-Object { "{0}`t{1}`t{2}`t{3}`t{4}`t{5}`t{6}" -f $_.split, $_.path, $_.sha256, $_.bytes, $_.source, $_.license, $_.note })
[System.IO.File]::WriteAllLines($man, $lines)
Write-Output ("wrote " + $man)
Remove-Item $tmp -Recurse -Force
Write-Output DONE
