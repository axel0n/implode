# Measure one implode configuration across the whole corpus, exactly like scripts/curve.ps1
# (same file list, same pinning, median of $Runs, roundtrip-verified), so the cells can be
# compared at equal time against the curve's zstd/xz rows. Emits TEMP/<Tag>.csv with the
# curve's column layout.
#
# Usage:
#   powershell -File scripts/probe_implode.ps1 -Mode balanced -Level 4 -Tag balanced4
#   powershell -File scripts/probe_implode.ps1 -Mode neutron -Tag neutron-j4 -Extra @("-j","4")
#
# `-Level 0` is the *mode default* (Fast/Balanced greedy, Neutron level 2) and is what the
# curve's spine uses, so probes at the default compare against the curve's own cells. Pass a
# real level (`-Level 4`, `-Level 9`) only when measuring a non-default effort on purpose:
# levels are not interchangeable for Neutron (level 4 and level 2 differ by 0.3-0.5 %).
param(
  [string]$Mode = "balanced",
  [int]$Level = 0,
  [string]$Tag = "probe",
  [string[]]$Extra = @(),
  [int]$Threads = 1,
  [int]$Runs = 2,
  [int]$CpuMask = 4,
  [string]$OutCsv = "",
  [string]$Filter = "",
  [string]$Exe = "",
  [switch]$Append
)

$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
$Sman = Join-Path $Repo "corpus-pinned\structured\MANIFEST"
$ImpExe = Join-Path $Repo "target\release\implode.exe"
if ($Exe -ne "") { $ImpExe = $Exe }
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("probe-" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
if ($OutCsv -eq "") { $OutCsv = Join-Path ([System.IO.Path]::GetTempPath()) "$Tag.csv" }

function Median([double[]]$v) { $s = $v | Sort-Object; return $s[[int]($s.Count / 2)] }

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
$Tmp = [System.IO.Path]::GetTempPath()
foreach ($tf in @("sourcetree.tar", "dictsrctext.bin", "enwik8-10m.bin")) {
  $Files += [pscustomobject]@{ path = (Join-Path $Tmp $tf); name = ("text/" + $tf); split = "ref" }
}
if ($Filter -ne "") { $Files = @($Files | Where-Object { $_.name -like ("*" + $Filter + "*") }) }
Write-Output ("files: {0}   config: {1} -l {2} -j {3} {4}   filter: '{5}'" -f $Files.Count, $Mode, $Level, $Threads, ($Extra -join ' '), $Filter)

function Invoke-Pinned {
  param([string[]]$ArgList)
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $ImpExe
  $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
  $q = foreach ($a in $ArgList) { if ($a -match '[\s"]') { '"' + ($a -replace '"', '\"') + '"' } else { $a } }
  $psi.Arguments = $q -join ' '
  $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
  $p = New-Object System.Diagnostics.Process; $p.StartInfo = $psi
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  [void]$p.Start()
  if ($CpuMask -ne 0) { try { $p.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
  [void]$p.StandardOutput.ReadToEnd(); [void]$p.StandardError.ReadToEnd()
  $p.WaitForExit(); $sw.Stop()
  if ($p.ExitCode -ne 0) { throw "$ImpExe exited $($p.ExitCode) (args: $($ArgList -join ' '))" }
  return $sw.Elapsed.TotalMilliseconds
}

New-Item -ItemType Directory -Force $Work | Out-Null
if (-not ($Append -and (Test-Path $OutCsv))) {
  "file,split,size,tool,config,comp_bytes,ratio,comp_ms,dec_ms,ok" | Set-Content $OutCsv
}
foreach ($f in $Files) {
  $fp = $f.path
  if (-not (Test-Path $fp)) { throw "missing $fp" }
  $size = (Get-Item $fp).Length
  $ohash = (Get-FileHash $fp -Algorithm SHA256).Hash
  $cf = Join-Path $Work "c.bin"; $of = Join-Path $Work "o.bin"
  $cms = @(); $dms = @(); $cbytes = 0
  $cargs = @("compress", $fp, "-o", $cf, "-m", $Mode, "-l", "$Level", "--dict", "none", "-j", "$Threads", "--no-verify") + $Extra
  for ($r = 0; $r -lt $Runs; $r++) {
    $cms += Invoke-Pinned $cargs
    $cbytes = (Get-Item $cf).Length
    $dms += Invoke-Pinned @("decompress", $cf, "-o", $of, "-j", "$Threads")
  }
  $ok = ((Get-FileHash $of -Algorithm SHA256).Hash -eq $ohash)
  if (-not $ok) { throw "ROUNDTRIP MISMATCH: $($f.name)" }
  $cm = Median($cms); $dm = Median($dms)
  ("{0},{1},{2},{3},{4},{5},{6:F4},{7:F1},{8:F1},{9}" -f $f.name, $f.split, $size, "implode", $Tag, $cbytes, ($cbytes / $size), $cm, $dm, $ok) | Add-Content $OutCsv
  Write-Output ("{0} {1}: ratio={2:F4} comp={3:F0}ms dec={4:F0}ms" -f $f.name, $Tag, ($cbytes / $size), $cm, $dm)
  Remove-Item $cf, $of -ErrorAction SilentlyContinue
}
Write-Output ("CSV: $OutCsv")
Write-Output DONE
