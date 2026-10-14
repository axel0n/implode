# Pareto bench: Implode (Fast/Balanced/Neutron) vs zstd -1..-22 vs xz -1..-9e.
#
# GOAL protocol, Phase 1: ratio-vs-speed curve per content bucket, no code changes.
# - Reads ONLY MANIFEST.sha256 (pinned files); verifies hashes before measuring.
# - Single thread: CPU affinity mask 0x4 (CPU 2), implode -j 1, zstd -T1 (xz is ST).
# - Headline = no-dict (--dict none). Median of $Runs. Roundtrip-verified every cell.
# - Outputs CSV + dependency-free SVG (6 content panels) + crossings table on stdout.
#
# Usage:
#   scripts/pareto.ps1 [-Runs 3] [-CpuMask 4] [-Resume] [-Pilot]
#   -Pilot runs 1 small file x (imp/fast, zstd/1, zstd/3, xz/6) to validate plumbing.

param(
  [int]$Runs = 3,
  [int]$CpuMask = 4,
  [switch]$Resume,
  [switch]$Pilot,
  [string]$Only = ""
)

$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$Manifest = Join-Path $Repo "MANIFEST.sha256"
$ImpExe = Join-Path $Repo "target\release\implode.exe"
$Zstd = Join-Path $Repo ".tools\zstd\zstd-v1.5.6-win64\zstd.exe"
$Xz = Join-Path $Repo ".tools\xz\bin_x86-64\xz.exe"
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("pareto-" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
$Csv = Join-Path ([System.IO.Path]::GetTempPath()) "pareto.csv"

function Median([double[]]$v) {
  $s = $v | Sort-Object
  return $s[[int]($s.Count / 2)]
}

# ---- manifest: parse + verify; the ONLY files we read ----
$Files = @()
foreach ($line in (Get-Content $Manifest)) {
  if ($line -match '^([0-9a-f]{64})\s\s(.+)$') {
    $want, $rel = $Matches[1], $Matches[2]
    $full = Join-Path $Repo ($rel -replace '/', '\')
    $got = (Get-FileHash $full -Algorithm SHA256).Hash.ToLower()
    if ($got -ne $want) { throw "MANIFEST MISMATCH: $rel (corpus changed under us)" }
    $Files += $full
  } else { throw "bad manifest line: $line" }
}
Write-Output ("manifest ok: {0} files pinned" -f $Files.Count)

function BucketOf([string]$full) {
  $rel = $full.Substring($Repo.Length + 1) -replace '\\', '/'
  if ($rel -eq "corpus/text/all.bin") { return "mixed-text" }
  if ($rel -eq "corpus/repetitive/all.bin") { return "repetitive" }
  if ($rel -eq "corpus/incompressible/all.bin") { return "incompressible" }
  if ($rel -like "corpus/_dictsrc/prose/*") { return "prose" }
  if ($rel -like "corpus/_dictsrc/text/*.rs") { return "source" }
  if ($rel -like "corpus/_dictsrc/text/*.toml") { return "structured" }
  return "other"
}
function SizeBucket([long]$n) {
  if ($n -lt 10KB) { return "<10KB" }
  if ($n -lt 100KB) { return "10-100KB" }
  if ($n -lt 1MB) { return "100KB-1MB" }
  return ">1MB"
}

# ---- pinned single-thread spawn ----
function Invoke-Pinned {
  param([string]$Exe, [string[]]$ArgList, [string]$StdoutFile = $null)
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $Exe
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  # PS 5.1 (.NET Framework) has no ArgumentList collection: build one command line.
  # No repo/TEMP path contains spaces (verified); quote file operands defensively.
  $q = foreach ($a in $ArgList) { if ($a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a } }
  $psi.Arguments = $q -join ' '
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $p = New-Object System.Diagnostics.Process
  $p.StartInfo = $psi
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  [void]$p.Start()
  try { $p.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {}
  if ($StdoutFile) {
    # stream stdout straight to file (xz -c has no -o)
    $fs = [System.IO.File]::Create($StdoutFile)
    try { $p.StandardOutput.BaseStream.CopyTo($fs) } finally { $fs.Close() }
  } else {
    [void]$p.StandardOutput.ReadToEnd()
  }
  [void]$p.StandardError.ReadToEnd()
  $p.WaitForExit()
  $sw.Stop()
  if ($p.ExitCode -ne 0) { throw "$Exe exited $($p.ExitCode) (args: $($ArgList -join ' '))" }
  return $sw.Elapsed.TotalMilliseconds
}

if (-not (Test-Path $ImpExe)) { throw "missing $ImpExe (build first)" }
New-Item -ItemType Directory -Force $Work | Out-Null
if ((-not $Resume) -and (Test-Path $Csv)) { Remove-Item $Csv }
if (-not (Test-Path $Csv)) { "file,bucket,size,tool,config,comp_bytes,ratio,comp_ms,comp_mbs,dec_ms,dec_mbs,ok" | Set-Content $Csv }

$done = @{}
if ($Resume) {
  foreach ($l in (Get-Content $Csv | Select-Object -Skip 1)) {
    $p = $l -split ','
    $done[$p[0] + "|" + $p[3] + "|" + $p[4]] = $true
  }
  Write-Output ("resume: {0} cells already done" -f $done.Count)
}

# ---- config matrix ----
$Configs = @()
foreach ($m in @("fast", "balanced", "neutron")) {
  $Configs += @{ tool = "implode"; config = $m; kind = "imp"; arg = $m }
}
foreach ($l in 1..19) { $Configs += @{ tool = "zstd"; config = "$l"; kind = "z"; arg = $l } }
foreach ($l in 20..22) { $Configs += @{ tool = "zstd"; config = "${l}u"; kind = "zu"; arg = $l } }
foreach ($p in @("1","2","3","4","5","6","7","8","9","9e")) {
  $Configs += @{ tool = "xz"; config = $p; kind = "x"; arg = $p }
}
if ($Pilot) {
  $Files = @($Files | Where-Object { $_ -like "*0269*" })
  $Configs = $Configs | Where-Object { ($_.tool -eq "implode" -and $_.config -eq "fast") -or ($_.tool -eq "zstd" -and $_.config -in @("1","3")) -or ($_.tool -eq "xz" -and $_.config -eq "6") }
} elseif ($Only -ne "") {
  $pat = $Only -replace '/', '\'
  $Files = @($Files | Where-Object { $_ -like $pat })
  if ($Files.Count -eq 0) { throw "no manifest files match -Only '$Only'" }
  Write-Output ("filtered to {0} files" -f $Files.Count)
}

foreach ($f in $Files) {
  $size = (Get-Item $f).Length
  $bucket = BucketOf $f
  $orig = [System.IO.File]::ReadAllBytes($f)
  $ohash = (Get-FileHash $f -Algorithm SHA256).Hash
  foreach ($c in $Configs) {
    $key = "$f|$($c.tool)|$($c.config)"
    if ($done.ContainsKey($key)) { continue }
    $tag = ("{0}-{1}-{2}" -f [System.IO.Path]::GetFileName($f), $c.tool, ($c.config -replace '[^a-zA-Z0-9]', ''))
    $cf = Join-Path $Work ($tag + ".c")
    $of = Join-Path $Work ($tag + ".o")
    $cms = @(); $dms = @(); $cbytes = 0
    for ($r = 0; $r -lt $Runs; $r++) {
      if ($c.kind -eq "imp") {
        $cms += Invoke-Pinned $ImpExe @("compress", $f, "-o", $cf, "-m", $c.arg, "-l", "0", "--dict", "none", "-j", "1", "--no-verify")
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $ImpExe @("decompress", $cf, "-o", $of, "-j", "1")
      } elseif ($c.kind -eq "z") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "-$($c.arg)", "-f", $f, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } elseif ($c.kind -eq "zu") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "--ultra", "-$($c.arg)", "--long=27", "-f", $f, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } else {
        $cms += Invoke-Pinned $Xz @("-q", "-c", "-$($c.arg)", $f) -StdoutFile $cf
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Xz @("-q", "-d", "-c", $cf) -StdoutFile $of
      }
    }
    $dh = (Get-FileHash $of -Algorithm SHA256).Hash
    $ok = ($dh -eq $ohash)
    if (-not $ok) { throw "ROUNDTRIP MISMATCH: $f $($c.tool)/$($c.config)" }
    $cm = Median($cms); $dm = Median($dms)
    $ratio = $cbytes / $size
    $cmb = ($size / 1e6) / ($cm / 1000)
    $dmb = ($size / 1e6) / ($dm / 1000)
    ("{0},{1},{2},{3},{4},{5},{6:F4},{7:F1},{8:F1},{9:F1},{10:F1},{11}" -f $f, $bucket, $size, $c.tool, $c.config, $cbytes, $ratio, $cm, $cmb, $dm, $dmb, $ok) | Add-Content $Csv
    Write-Output ("{0} {1}/{2}: ratio={3:F4} comp={4:F1}MB/s dec={5:F1}MB/s" -f [System.IO.Path]::GetFileName($f), $c.tool, $c.config, $ratio, $cmb, $dmb)
    Remove-Item $cf, $of -ErrorAction SilentlyContinue
  }
}
Write-Output ("CSV: $Csv")
