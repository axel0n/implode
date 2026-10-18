# TRACK-2 analysis: is any Implode mode on the size/speed frontier against zstd?
#
# Inputs are caches only - no measurement happens here:
#   bench-cache/results.csv   implode rows (sizes + in-process times from IMPLODE_TRACE)
#   bench-cache/rivals.json   zstd L1..L9 per file sha (wall ms, includes tool spawn)
# Tier: T1 (8 MiB slices), -j1, no floor. Both tools single-threaded.
#
# Fairness: every wall-clock number carries the process spawn/IO floor, which differs per
# tool and dwarfs a 10 ms decode. So wall numbers have the *measured* floor subtracted
# (bench prints it: zstd ~21 ms). Implode in-process times (c_us/d_us) need no correction.
param(
  [string]$ImplodeConfig = "implode:fast@0/j1/floor0mb",
  [string]$Label = "fast@0 -j1",
  [double]$SpawnMs = 21.0
)
$ErrorActionPreference = "Stop"
$Repo = Split-Path -Parent $PSScriptRoot
$rows = Import-Csv (Join-Path $Repo "bench-cache\results.csv")
$rivals = (Get-Content (Join-Path $Repo "bench-cache\rivals.json") -Raw | ConvertFrom-Json).cells

# Best (last) implode row per file for the config under test.
$mine = @{}
foreach ($r in ($rows | Where-Object { $_.config -eq $ImplodeConfig })) { $mine[$r.file_sha] = $r }
if ($mine.Count -eq 0) { throw "no rows for config '$ImplodeConfig' in results.csv" }

# zstd: sha -> level -> cell
$zs = @{}
foreach ($p in $rivals.PSObject.Properties) {
  $k = $p.Name -split '\|'
  if ($k[1] -ne 'zstd') { continue }
  if (-not $zs.ContainsKey($k[0])) { $zs[$k[0]] = @{} }
  $zs[$k[0]][[int]$k[3]] = $p.Value
}
$levels = 1..9

Write-Host "=== TRACK 2: $Label vs zstd -1..-9, T1 slices, both single-threaded ==="
Write-Host ("(wall times are spawn-corrected by {0} ms; implode c_us/d_us are in-process)" -f $SpawnMs)
Write-Host ""
$hdr = "{0,-26} {1,9} {2,7} {3,7} | {4,9} {5,3} {6,7} {7,7} | {8}"
Write-Host ($hdr -f "file", "impl bytes", "c_ms", "d_ms", "zstd bst", "lvl", "c_ms", "d_ms", "verdict")

$files = $mine.Keys | Sort-Object
$tot = @{ mine = 0; z6 = 0; z9 = 0; zmin = 0; mc = 0.0; md = 0.0; zc = 0.0; zd = 0.0 }
$dominatedBy = @{}
$frontierFiles = @()
foreach ($sha in $files) {
  $m = $mine[$sha]
  if (-not $zs.ContainsKey($sha)) { Write-Host ("skip (no zstd cache): {0}" -f $m.file); continue }
  $mb = [int]$m.bytes
  # in-process if present, else wall - floor
  $mcNet = if ($m.comp_us -and [int]$m.comp_us -gt 0) { [double]$m.comp_us / 1000.0 } else { [double]$m.comp_ms - $SpawnMs }
  $mdNet = if ($m.dec_us -and [int]$m.dec_us -gt 0) { [double]$m.dec_us / 1000.0 } else { [double]$m.dec_ms - $SpawnMs }
  $mcWall = [double]$m.comp_ms; $mdWall = [double]$m.dec_ms

  # best zstd level by size, and dominance check across all levels
  $bestLvl = $null; $bestBytes = [int]::MaxValue
  $dom = @()
  foreach ($L in $levels) {
    $c = $zs[$sha][$L]
    if ($null -eq $c) { continue }
    $zb = [int]$c.bytes
    $zcNet = [double]$c.comp_ms - $SpawnMs
    $zdNet = [double]$c.dec_ms - $SpawnMs
    if ($zb -lt $bestBytes) { $bestBytes = $zb; $bestLvl = $L }
    # Dominates on size+encode: no larger and no slower to encode (one strict).
    if ($zb -le $mb -and $zcNet -le $mcNet -and ($zb -lt $mb -or $zcNet -lt $mcNet)) { $dom += "zstd:$L(enc)" }
    # Dominates on size+decode too: strictly better in all three.
    if ($zb -le $mb -and $zcNet -le $mcNet -and $zdNet -le $mdNet -and ($zb -lt $mb -or $zcNet -lt $mcNet -or $zdNet -lt $mdNet)) { $dom += "zstd:$L(all3)" }
  }
  $bc = $zs[$sha][$bestLvl]
  $bcNet = [double]$bc.comp_ms - $SpawnMs
  $bdNet = [double]$bc.dec_ms - $SpawnMs
  $verdict = if ($dom.Count -gt 0) { ($dom | Select-Object -Unique) -join "," } else { "ON FRONTIER" }
  if ($dom.Count -eq 0) { $frontierFiles += $m.file }
  foreach ($d in ($dom | Select-Object -Unique)) { if (-not $dominatedBy.ContainsKey($d)) { $dominatedBy[$d] = 0 }; $dominatedBy[$d]++ }
  Write-Host ($hdr -f $m.file, $mb, ("{0:F1}" -f $mcNet), ("{0:F1}" -f $mdNet), $bestBytes, $bestLvl, ("{0:F1}" -f $bcNet), ("{0:F1}" -f $bdNet), $verdict)

  $tot.mine += $mb
  $tot.zmin += $bestBytes
  if ($zs[$sha].ContainsKey(6)) { $tot.z6 += [int]$zs[$sha][6].bytes; $tot.zc += [double]$zs[$sha][6].comp_ms - $SpawnMs; $tot.zd += [double]$zs[$sha][6].dec_ms - $SpawnMs }
  if ($zs[$sha].ContainsKey(9)) { $tot.z9 += [int]$zs[$sha][9].bytes }
  $tot.mc += $mcNet; $tot.md += $mdNet
}
Write-Host ""
Write-Host ("TOTAL  implode {0,10} B   c {1,7:F0} ms  d {2,7:F0} ms" -f $tot.mine, $tot.mc, $tot.md)
Write-Host ("       zstd:6  {0,10} B   c {1,7:F0} ms  d {2,7:F0} ms   ({3:+0.00;-0.00}% bytes)" -f $tot.z6, $tot.zc, $tot.zd, (100.0 * ($tot.z6 - $tot.mine) / $tot.mine))
Write-Host ("       zstd:9  {0,10} B                                            ({1:+0.00;-0.00}% bytes)" -f $tot.z9, (100.0 * ($tot.z9 - $tot.mine) / $tot.mine))
Write-Host ""
Write-Host ("files where the config is NOT dominated by any zstd -1..-9: {0} of {1}" -f $frontierFiles.Count, $files.Count)
if ($frontierFiles.Count -gt 0) { Write-Host ("   -> {0}" -f ($frontierFiles -join ", ")) }
Write-Host "dominating levels (file count):"
foreach ($k in ($dominatedBy.Keys | Sort-Object)) { Write-Host ("   {0,-18} {1}" -f $k, $dominatedBy[$k]) }
