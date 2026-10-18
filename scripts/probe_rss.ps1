# TRACK-3(b) peak RSS probe: compress and decompress 100 MB and 1 GB.
#
# The inputs are built deterministically from the pinned corpus (the 25 non-slice files,
# concatenated in name order and truncated), so the probe is reproducible without touching
# `corpus/`. Peak working set is the OS-tracked `PeakWorkingSet64`, polled every 20 ms while
# the process runs, plus `WorkingSet64` in case the peak lands between two polls.
#
# Reported per (input, direction): peak MiB, the ratio to the input size, and the wall time,
# so an avoidable spike can be told apart from the working set the output buffer costs.
param(
  [string]$Sizes = "100mb,1gb",
  [int]$Threads = 0,
  [string]$Exe = "",
  [switch]$Keep
)
$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent $PSScriptRoot
if ([string]::IsNullOrWhiteSpace($Exe)) { $Exe = Join-Path $Repo "target\release\implode.exe" }
$Tmp = Join-Path $env:TEMP "implode-rss"
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null

function Build-Input([long]$target, [string]$path) {
  if ((Test-Path $path) -and (Get-Item $path).Length -eq $target) { return }
  $srcs = Get-ChildItem (Join-Path $Repo "corpus-pinned") -Recurse -File |
    Where-Object { $_.FullName -notlike '*slices*' -and $_.Length -gt 0 } | Sort-Object FullName
  if ($srcs.Count -eq 0) { throw "no pinned files to build from" }
  $fs = [System.IO.File]::Create($path)
  try {
    $written = 0L
    while ($written -lt $target) {
      foreach ($s in $srcs) {
        if ($written -ge $target) { break }
        $chunk = [Math]::Min([long]$s.Length, $target - $written)
        $bytes = New-Object byte[] $chunk
        $in = [System.IO.File]::OpenRead($s.FullName)
        try { $in.Read($bytes, 0, $chunk) | Out-Null } finally { $in.Dispose() }
        $fs.Write($bytes, 0, [int]$chunk)
        $written += $chunk
      }
    }
  } finally { $fs.Dispose() }
  Write-Host ("built {0} ({1} MiB)" -f $path, [math]::Round((Get-Item $path).Length / 1MB, 1))
}

# Native stderr under $ErrorActionPreference=Stop is terminating in PS 5.1, so every tool call
# goes through Process with redirects (same approach as scripts/bench.ps1), and the peak is
# sampled from the same object.
function Run-Peak([string]$prog, [string[]]$argv) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $prog
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.CreateNoWindow = $true
  $psi.Arguments = ($argv | ForEach-Object { if ($_ -match '[\s"]') { '"' + $_ + '"' } else { $_ } }) -join ' '
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $p = [System.Diagnostics.Process]::Start($psi)
  $peak = 0L
  # `Process.WorkingSet64` on the object returned by `Process.Start` goes stale after the
  # first read (it reported a flat 3 MiB while the process held 2.7 GiB), so every sample is
  # a fresh `Get-Process`, and `PeakWorkingSet64` from that snapshot is monotonic.
  while (-not $p.HasExited) {
    $g = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
    if ($g) {
      if ($g.PeakWorkingSet64 -gt $peak) { $peak = $g.PeakWorkingSet64 }
      if ($g.WorkingSet64 -gt $peak) { $peak = $g.WorkingSet64 }
    }
    Start-Sleep -Milliseconds 20
  }
  $g = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
  if ($g -and $g.PeakWorkingSet64 -gt $peak) { $peak = $g.PeakWorkingSet64 }
  $sw.Stop()
  $err = $p.StandardError.ReadToEnd()
  $null = $p.StandardOutput.ReadToEnd()
  return [pscustomobject]@{ peak = $peak; ms = $sw.Elapsed.TotalMilliseconds; exit = $p.ExitCode; err = $err }
}

$rows = @()
foreach ($size in ($Sizes -split ',')) {
  $size = $size.Trim().ToLower()
  $target = switch ($size) { "100mb" { 100MB } "1gb" { 1GB } default { throw "unknown size '$size'" } }
  $src = Join-Path $Tmp "in-$size.bin"
  Build-Input $target $src
  $vdx = Join-Path $Tmp "out-$size.vdx"
  $out = Join-Path $Tmp "rt-$size.bin"
  Remove-Item $vdx, $out -Force -ErrorAction SilentlyContinue
  Write-Host ("compress {0}, Balanced, -j{1} ..." -f $size, $Threads)
  $c = Run-Peak $Exe @("compress", $src, "-o", $vdx, "-m", "balanced", "-l", "0", "--dict", "none", "-j", "$Threads", "--no-verify")
  if ($c.exit -ne 0) { throw "compress failed: $($c.err)" }
  $csize = (Get-Item $vdx).Length
  Write-Host ("decompress {0} ..." -f $size)
  $d = Run-Peak $Exe @("decompress", $vdx, "-o", $out, "-j", "$Threads")
  if ($d.exit -ne 0) { throw "decompress failed: $($d.err)" }
  $rows += [pscustomobject]@{
    input = $size
    in_mib = [math]::Round($target / 1MB, 1)
    csize_mib = [math]::Round($csize / 1MB, 2)
    ratio = [math]::Round($csize / $target, 4)
    c_peak_mib = [math]::Round($c.peak / 1MB, 1)
    c_x = [math]::Round($c.peak / $target, 2)
    c_s = [math]::Round($c.ms / 1000, 1)
    d_peak_mib = [math]::Round($d.peak / 1MB, 1)
    d_x = [math]::Round($d.peak / $target, 2)
    d_s = [math]::Round($d.ms / 1000, 1)
  }
}

Write-Host ""
Write-Host ("=== TRACK 3(b): peak RSS, Balanced L0, -j{0} (0 = auto), {1} logical CPUs ===" -f $Threads, [Environment]::ProcessorCount)
Write-Host ("{0,-6} {1,7} {2,8} {3,8} {4,10} {5,8} {6,7} {7,10} {8,8} {9,7}" -f "input", "in_MiB", "csize_MiB", "ratio", "c_peak_MiB", "c_x", "c_s", "d_peak_MiB", "d_x", "d_s")
foreach ($r in $rows) {
  Write-Host ("{0,-6} {1,7} {2,8} {3,8} {4,10} {5,8} {6,7} {7,10} {8,8} {9,7}" -f $r.input, $r.in_mib, $r.csize_mib, $r.ratio, $r.c_peak_mib, $r.c_x, $r.c_s, $r.d_peak_mib, $r.d_x, $r.d_s)
}
Write-Host ""
Write-Host "c_x / d_x are peaks as a multiple of the *input* size; compare against the negligible"
Write-Host "compressed size in csize_MiB for compress, and against 1.0 (the output itself) for decode."
if (-not $Keep) { }
$rows | Export-Csv (Join-Path $Tmp "rss.csv") -NoTypeInformation
Write-Host ("csv -> {0}" -f (Join-Path $Tmp "rss.csv"))
