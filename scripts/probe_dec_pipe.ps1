# TRACK-1 decode-pipeline A/B: baseline v0.3.0 binary vs the split expand loop.
#
# One compress per file (single-threaded, so one chunk), then four decode variants of the
# *same* .vdx, each pinned to CPU 2 (mask 0x4) and repeated `-Reps` times:
#
#   base    target/release/implode.exe from before the change (saved copy)
#   inline  the split code with the metadata decoded inline (IMPLODE_DEC_PIPE unset)
#   pipe1   metadata decoded in batches on the same thread (IMPLODE_DEC_PIPE=1)
#   pipe2   metadata decoded on a producer thread (IMPLODE_DEC_PIPE=2)
#
# `inline` vs `base` is the cost of the refactor itself; `pipe1`/`pipe2` vs `inline` is what
# the split buys. Every variant's output is hashed against the input, so a fast wrong answer
# cannot pass. Times are the CLI's in-process `dec_us` (min of -Reps): process spawn and the
# file I/O are outside it. Tier: T1 (8 MiB slices) - see docs/BENCH.md.
param(
  [string]$Files = "logs__apache.log,logs__linux.log,logs__mac.log,exe__git.elf,owid-energy.csv,text__enwik8-10m.bin,exe__notepad.exe,text__sourcetree.tar",
  [string]$Mode = "balanced",
  [int]$Level = 0,
  [int]$Reps = 5,
  [int]$Threads = 1,
  [string]$BaselineExe = "$env:TEMP\implode-baseline.exe",
  [switch]$Keep
)
$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent $PSScriptRoot
$Exe = Join-Path $Repo "target\release\implode.exe"
$Slices = Join-Path $Repo "corpus-pinned\slices\t1"
$Tmp = Join-Path $env:TEMP "implode-decpipe"
New-Item -ItemType Directory -Force -Path $Tmp | Out-Null
if (-not (Test-Path $BaselineExe)) { throw "baseline binary not found: $BaselineExe" }

# Native stderr under $ErrorActionPreference=Stop is a terminating error in PS 5.1, so every
# tool call goes through Process with redirects (same approach as scripts/bench.ps1), and the
# CPU pin is set on the process, not on the shell.
function Run([string]$prog, [string[]]$argv, [hashtable]$env = @{}, [int]$mask = 4) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $prog
  $psi.UseShellExecute = $false
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  $psi.CreateNoWindow = $true
  foreach ($k in $env.Keys) { $psi.EnvironmentVariables[$k] = $env[$k] }
  $psi.Arguments = ($argv | ForEach-Object { if ($_ -match '[\s"]') { '"' + $_ + '"' } else { $_ } }) -join ' '
  $p = [System.Diagnostics.Process]::Start($psi)
  if ($mask -gt 0) { try { $p.ProcessorAffinity = [IntPtr]$mask } catch { } }
  $o = $p.StandardOutput.ReadToEnd()
  $e = $p.StandardError.ReadToEnd()
  $p.WaitForExit()
  return [pscustomobject]@{ out = $o; err = $e; exit = $p.ExitCode }
}

function TraceUs([string]$err, [string]$field) {
  $m = [regex]::Match($err, ("IMPLODE_TRACE[^\r\n]*?\b" + $field + "=(\d+)"))
  if ($m.Success) { return [int]$m.Groups[1].Value }
  return -1
}

$variants = @(
  @{ name = "base"; exe = $BaselineExe; env = @{ IMPLODE_TRACE = "1" }; mask = 4 },
  # 0 forces the metadata to be decoded inline; without it the container path now picks the
  # split automatically when it has one worker.
  @{ name = "inline"; exe = $Exe; env = @{ IMPLODE_TRACE = "1"; IMPLODE_DEC_PIPE = "0" }; mask = 4 },
  @{ name = "pipe1"; exe = $Exe; env = @{ IMPLODE_TRACE = "1"; IMPLODE_DEC_PIPE = "1" }; mask = 4 },
  # The producer thread needs a second *physical* core to overlap with the consumer: pinning
  # both to one core (or to its SMT sibling) turns the pipeline into a batch round-trip plus
  # context switches. Ryzen 5 3600: logical 2 and 3 are SMT siblings, so pipe2 gets 2 and 4.
  @{ name = "pipe2"; exe = $Exe; env = @{ IMPLODE_TRACE = "1"; IMPLODE_DEC_PIPE = "2" }; mask = 20 },
  # No override: what the shipped container path actually does at this thread count.
  @{ name = "auto"; exe = $Exe; env = @{ IMPLODE_TRACE = "1" }; mask = 20 }
)

$rows = @()
$warm = 0
foreach ($name in ($Files -split ',')) {
  $name = $name.Trim(); if ($name -eq "") { continue }
  $src = Join-Path $Slices $name
  if (-not (Test-Path $src)) { Write-Warning "missing slice: $name"; continue }
  $vdx = Join-Path $Tmp "s.vdx"
  $r0 = Run $Exe @("compress", $src, "-o", $vdx, "-m", $Mode, "-l", "$Level", "--dict", "none", "-j", "$Threads", "--no-verify")
  if ($r0.exit -ne 0) { throw "compress failed: ${name}: $($r0.err)" }
  $in_bytes = (Get-Item $src).Length
  $in_sha = (Get-FileHash $src -Algorithm SHA256).Hash
  $row = [ordered]@{ file = $name; mib = [math]::Round($in_bytes / 1MB, 2) }
  $hashes = @{}
  foreach ($v in $variants) {
    $best = [int]::MaxValue
    $of = Join-Path $Tmp "$($v.name).bin"
    for ($i = 0; $i -lt $Reps; $i++) {
      $m = if ($Threads -gt 1) { 0 } else { $v.mask }
      $r = Run $v.exe @("decompress", $vdx, "-o", $of, "-j", "$Threads") $v.env $m
      if ($r.exit -ne 0) { throw "decompress failed ($name $($v.name)): $($r.err)" }
      $us = TraceUs $r.err "dec_us"
      if ($us -ge 0 -and $us -lt $best) { $best = $us }
    }
    if ($best -eq [int]::MaxValue) { throw "no dec_us in trace ($name $($v.name)): $($r.err)" }
    $hashes[$v.name] = (Get-FileHash $of -Algorithm SHA256).Hash
    $row[$v.name] = $best
  }
  # correctness: every variant must reproduce the input bit for bit
  $bad = @($hashes.Keys | Where-Object { $hashes[$_] -ne $in_sha })
  $row.ok = if ($bad.Count -eq 0) { "ok" } else { "MISMATCH:" + ($bad -join ",") }
  if ($row.ok -eq "ok") { $warm++ }
  $rows += [pscustomobject]$row
}

Write-Host ""
Write-Host ("=== TRACK 1: decode pipeline A/B, T1, {0}@{1}, compress and decode -j{2}, min of {3} ===" -f $Mode, $Level, $Threads, $Reps)
if ($Threads -le 1) {
  Write-Host "affinity: base/inline/pipe1 pinned to core 2 (0x4); pipe2/auto pinned to cores 2 and 4 (0x14) so the producer can overlap on a second physical core"
} else {
  Write-Host "affinity: unpinned (multi-thread run); pipe1/pipe2 force the split, inline/auto are the shipped choices"
}
Write-Host ("baseline exe: {0} ({1:yyyy-MM-dd HH:mm})" -f $BaselineExe, (Get-Item $BaselineExe).LastWriteTime)
Write-Host ""
$hdr = "{0,-26} {1,6} {2,9} {3,9} {4,9} {5,9} {6,9}  {7,7} {8,7} {9,7}  {10}"
Write-Host ($hdr -f "file", "MiB", "base_us", "inline", "pipe1", "pipe2", "auto", "inl%", "p1%", "p2%", "sha")
$tot = @{ mib = 0.0; base = 0; inline = 0; pipe1 = 0; pipe2 = 0; auto = 0 }
foreach ($r in $rows) {
  $tot.mib += $r.mib; $tot.base += $r.base; $tot.inline += $r.inline; $tot.pipe1 += $r.pipe1; $tot.pipe2 += $r.pipe2; $tot.auto += $r.auto
  $pc = { param($a, $b) if ($a -gt 0) { 100.0 * ($b - $a) / $a } else { 0.0 } }
  Write-Host ($hdr -f $r.file, $r.mib, $r.base, $r.inline, $r.pipe1, $r.pipe2, $r.auto,
    ("{0:+0.0;-0.0}" -f (& $pc $r.base $r.inline)),
    ("{0:+0.0;-0.0}" -f (& $pc $r.base $r.pipe1)),
    ("{0:+0.0;-0.0}" -f (& $pc $r.base $r.pipe2)),
    $r.ok)
}
$pc = { param($a, $b) if ($a -gt 0) { 100.0 * ($b - $a) / $a } else { 0.0 } }
$mb = { param($us) if ($us -gt 0) { ($tot.mib / ($us / 1e6)) } else { 0.0 } }
Write-Host ""
Write-Host ("TOTAL {0:F1} MiB  base {1} us ({2:F1} MB/s)  inline {3} us ({4:F1} MB/s, {5:+0.0;-0.0}%)" -f $tot.mib, $tot.base, (& $mb $tot.base), $tot.inline, (& $mb $tot.inline), (& $pc $tot.base $tot.inline))
Write-Host ("                 pipe1 {0} us ({1:F1} MB/s, {2:+0.0;-0.0}%)  pipe2 {3} us ({4:F1} MB/s, {5:+0.0;-0.0}%)  auto {6} us ({7:F1} MB/s, {8:+0.0;-0.0}%)" -f $tot.pipe1, (& $mb $tot.pipe1), (& $pc $tot.base $tot.pipe1), $tot.pipe2, (& $mb $tot.pipe2), (& $pc $tot.base $tot.pipe2), $tot.auto, (& $mb $tot.auto), (& $pc $tot.base $tot.auto))
Write-Host ("decoded outputs identical to the input: {0} of {1} files" -f $warm, $rows.Count)
Write-Host ("csv -> {0}" -f (Join-Path $Tmp "dec_pipe.csv"))
$rows | Export-Csv (Join-Path $Tmp "dec_pipe.csv") -NoTypeInformation
if (-not $Keep) { }
