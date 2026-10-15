# Structured-corpus curve (step 3): Implode F/B/N vs zstd -1..-19 (+long) vs xz -1..-9e.
#
# Files: corpus-pinned/structured/MANIFEST (sha-verified) + text trio
# (sourcetree.tar + dictsrctext.bin in TEMP, enwik8 10 MB head slice).
# Single thread (affinity 0x4), implode -j1 -l0 --dict none, zstd -T1, xz ST stdin mode.
# Median of $Runs, roundtrip-verified every cell, CSV to TEMP (uncommitted).
#
# Usage: powershell -ExecutionPolicy Bypass -File scripts/curve.ps1 [-Runs 2] [-Resume] [-Only <substr>]

param([int]$Runs = 2, [int]$CpuMask = 4, [switch]$Resume, [string]$Only = "")

$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$Sman = Join-Path $Repo "corpus-pinned\structured\MANIFEST"
$ImpExe = Join-Path $Repo "target\release\implode.exe"
$Zstd = Join-Path $Repo ".tools\zstd\zstd-v1.5.6-win64\zstd.exe"
$Xz = Join-Path $Repo ".tools\xz\bin_x86-64\xz.exe"
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("curve-" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
$Csv = Join-Path ([System.IO.Path]::GetTempPath()) "curve.csv"

function Median([double[]]$v) {
  $s = $v | Sort-Object
  return $s[[int]($s.Count / 2)]
}

# ---- file list: structured manifest (sha-verified) + text trio ----
$Files = @()
foreach ($line in (Get-Content $Sman)) {
  if ($line.StartsWith("#") -or $line.Trim() -eq "") { continue }
  $p = $line -split "`t"
  if ($p.Count -lt 7) { throw "bad manifest line: $line" }
  $full = Join-Path $Repo ("corpus-pinned/structured/" + ($p[1] -replace '/', '\'))
  $got = (Get-FileHash $full -Algorithm SHA256).Hash.ToLower()
  if ($got -ne $p[2]) { throw "MANIFEST MISMATCH: $($p[1])" }
  $Files += [pscustomobject]@{ path = $full; name = $p[1]; split = $p[0] }
}
Write-Output ("structured manifest ok: {0} files" -f $Files.Count)

# Text trio (built once, deterministic).
$tar = Join-Path ([System.IO.Path]::GetTempPath()) "sourcetree.tar"
if (!(Test-Path $tar)) {
  & tar.exe -cf $tar -C (Join-Path $Repo "implode-core") src -C (Join-Path $Repo "implode-cli") src
  if ($LASTEXITCODE -ne 0) { throw "tar failed" }
}
$dst2 = Join-Path ([System.IO.Path]::GetTempPath()) "dictsrctext.bin"
if (!(Test-Path $dst2)) {
  $ms = New-Object System.IO.MemoryStream
  foreach ($f in (Get-ChildItem (Join-Path $Repo "corpus/_dictsrc/text") -File -Filter *.rs | Sort-Object Name)) {
    $b = [System.IO.File]::ReadAllBytes($f.FullName); $ms.Write($b, 0, $b.Length)
  }
  [System.IO.File]::WriteAllBytes($dst2, $ms.ToArray())
}
$en10 = Join-Path ([System.IO.Path]::GetTempPath()) "enwik8-10m.bin"
if (!(Test-Path $en10)) {
  $b = [System.IO.File]::ReadAllBytes((Join-Path $Repo "corpus/enwik8/all.bin"))
  $o = [System.IO.File]::Create($en10)
  try { $o.Write($b, 0, 10 * 1000 * 1000) } finally { $o.Close() }
}
foreach ($t in @($tar, $dst2, $en10)) {
  $Files += [pscustomobject]@{ path = $t; name = ("text/" + [System.IO.Path]::GetFileName($t)); split = "ref" }
}

function Invoke-Pinned {
  param([string]$Exe, [string[]]$ArgList, [string]$StdoutFile = $null)
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $Exe
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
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

# xz via cmd file-redirect (stdin mode: file-operand emits +25 KB on matched
# data; OS-level redirect has no pipe-deadlock risk). No spaces in any path.
function Invoke-Xz {
  param([string[]]$XZArgs, [string]$InFile, [string]$OutFile)
  foreach ($p in @($InFile, $OutFile)) { if ($p -match '\s') { throw "space in path: $p" } }
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = "cmd.exe"
  $psi.Arguments = "/c $Xz $($XZArgs -join ' ') < $InFile > $OutFile"
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $pp = [System.Diagnostics.Process]::Start($psi)
  try { $pp.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {}
  $pp.WaitForExit()
  $sw.Stop()
  if ($pp.ExitCode -ne 0) { throw "xz failed ($($XZArgs -join ' '))" }
  return $sw.Elapsed.TotalMilliseconds
}

if (-not (Test-Path $ImpExe)) { throw "missing $ImpExe (build first)" }
New-Item -ItemType Directory -Force $Work | Out-Null
if ((-not $Resume) -and (Test-Path $Csv)) { Remove-Item $Csv }
if (-not (Test-Path $Csv)) { "file,split,size,tool,config,comp_bytes,ratio,comp_ms,dec_ms,ok" | Set-Content $Csv }

$done = @{}
if ($Resume) {
  foreach ($l in (Get-Content $Csv | Select-Object -Skip 1)) {
    $p = $l -split ','
    $done[$p[0] + "|" + $p[3] + "|" + $p[4]] = $true
  }
  Write-Output ("resume: {0} cells already done" -f $done.Count)
}

$Configs = @()
foreach ($m in @("fast", "balanced", "neutron")) { $Configs += @{ tool = "implode"; config = $m; kind = "imp"; arg = $m } }
foreach ($l in 1..19) { $Configs += @{ tool = "zstd"; config = "$l"; kind = "z"; arg = $l } }
$Configs += @{ tool = "zstd"; config = "19-long27"; kind = "zl27"; arg = "19" }
foreach ($l in 20..22) { $Configs += @{ tool = "zstd"; config = "${l}u"; kind = "zu"; arg = $l } }
$Configs += @{ tool = "zstd"; config = "22u-long31"; kind = "zl31"; arg = "22" }
foreach ($p in @("1", "2", "3", "4", "5", "6", "7", "8", "9", "9e")) { $Configs += @{ tool = "xz"; config = $p; kind = "x"; arg = $p } }

if ($Only -ne "") {
  $Files = @($Files | Where-Object { $_.name -like ("*" + $Only + "*") })
  if ($Files.Count -eq 0) { throw "no files match -Only '$Only'" }
  Write-Output ("filtered to {0} files" -f $Files.Count)
}

foreach ($f in $Files) {
  $fp = $f.path
  $size = (Get-Item $fp).Length
  $ohash = (Get-FileHash $fp -Algorithm SHA256).Hash
  # Neutron on huge inputs is brutal single-thread; the corpus caps at ~16 MB.
  $cfgs = $Configs
  if ($size -gt 20 * 1000 * 1000) {
    $cfgs = @($Configs | Where-Object { -not ($_.tool -eq "implode" -and $_.config -eq "neutron") })
  }
  foreach ($c in $cfgs) {
    $key = "$($f.name)|$($c.tool)|$($c.config)"
    if ($done.ContainsKey($key)) { continue }
    $tag = ("{0}-{1}-{2}" -f (($f.name -replace '[^A-Za-z0-9]', '')), $c.tool, ($c.config -replace '[^a-zA-Z0-9]', ''))
    $cf = Join-Path $Work ($tag + ".c")
    $of = Join-Path $Work ($tag + ".o")
    $cms = @(); $dms = @(); $cbytes = 0
    for ($r = 0; $r -lt $Runs; $r++) {
      if ($c.kind -eq "imp") {
        $cms += Invoke-Pinned $ImpExe @("compress", $fp, "-o", $cf, "-m", $c.arg, "-l", "0", "--dict", "none", "-j", "1", "--no-verify")
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $ImpExe @("decompress", $cf, "-o", $of, "-j", "1")
      } elseif ($c.kind -eq "z") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "-$($c.arg)", "-f", $fp, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } elseif ($c.kind -eq "zl27") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "-19", "--long=27", "-f", $fp, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } elseif ($c.kind -eq "zu") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "--ultra", "-$($c.arg)", "--long=27", "-f", $fp, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } elseif ($c.kind -eq "zl31") {
        $cms += Invoke-Pinned $Zstd @("-q", "-T1", "--ultra", "-22", "--long=31", "-f", $fp, "-o", $cf)
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)
      } else {
        $cms += Invoke-Xz @("-q", "-$($c.arg)", "-c") $fp $cf
        $cbytes = (Get-Item $cf).Length
        $dms += Invoke-Xz @("-q", "-d", "-c") $cf $of
      }
    }
    $dh = (Get-FileHash $of -Algorithm SHA256).Hash
    $ok = ($dh -eq $ohash)
    if (-not $ok) { throw "ROUNDTRIP MISMATCH: $($f.name) $($c.tool)/$($c.config)" }
    $cm = Median($cms); $dm = Median($dms)
    ("{0},{1},{2},{3},{4},{5},{6:F4},{7:F1},{8:F1},{9}" -f $f.name, $f.split, $size, $c.tool, $c.config, $cbytes, ($cbytes / $size), $cm, $dm, $ok) | Add-Content $Csv
    Write-Output ("{0} {1}/{2}: ratio={3:F4} comp={4:F0}ms dec={5:F0}ms" -f $f.name, $c.tool, $c.config, ($cbytes / $size), $cm, $dm)
    Remove-Item $cf, $of -ErrorAction SilentlyContinue
  }
}
Write-Output ("CSV: $Csv")
Write-Output DONE
