# Pareto analysis: reads pareto.csv, writes pareto.svg + prints crossings/size tables.
# Usage: powershell -ExecutionPolicy Bypass -File scripts/pareto_plot.ps1 [csv] [svg]

param(
  [string]$Csv = (Join-Path ([System.IO.Path]::GetTempPath()) "pareto.csv"),
  [string]$Svg = (Join-Path ([System.IO.Path]::GetTempPath()) "pareto.svg")
)

$rows = Import-Csv $Csv
# median per (bucket, tool, config)
$groups = @{}
foreach ($r in $rows) {
  $k = "$($r.bucket)|$($r.tool)|$($r.config)"
  if (-not $groups.ContainsKey($k)) { $groups[$k] = @() }
  $groups[$k] += $r
}
$med = @()
foreach ($k in $groups.Keys) {
  $g = $groups[$k]
  $sr = ($g | ForEach-Object { [double]$_.ratio } | Sort-Object)
  $sc = ($g | ForEach-Object { [double]$_.comp_mbs } | Sort-Object)
  $sd = ($g | ForEach-Object { [double]$_.dec_mbs } | Sort-Object)
  $n = $sr.Count
  $med += [pscustomobject]@{
    bucket = $g[0].bucket; tool = $g[0].tool; config = $g[0].config; n = $n
    ratio = $sr[[int][Math]::Floor(($n-1)/2)]; mbs = $sc[[int][Math]::Floor(($n-1)/2)]; dec = $sd[[int][Math]::Floor(($n-1)/2)]
  }
}

function LogX([double]$v) { return [Math]::Log10([Math]::Max($v, 0.03)) }

# ---------- SVG: 6 content panels ----------
$buckets = @("mixed-text", "prose", "source", "structured", "repetitive", "incompressible")
$PW = 340; $PH = 250; $ML = 52; $MT = 26
$W = $ML * 2 + $PW * 3 + 30; $H = $MT * 2 + $PH * 2 + 60
$parts = @()
$parts +=  '<svg xmlns=''http://www.w3.org/2000/svg'' width=''{0}'' height=''{1}'' font-family=''sans-serif'' font-size=''11''>' -f $W, $H
$parts +=  '<rect width=''100%'' height=''100%'' fill=''white''/>'
$parts +=  '<text x=''16'' y=''20''>Implode vs zstd/xz: ratio vs compress MB/s (log x). Stars=implode F/B/N medians. Single thread, no-dict, median of 3.</text>'

$zord = @("1","2","3","4","5","6","7","8","9","10","11","12","13","14","15","16","17","18","19","20u","21u","22u")
$xord = @("1","2","3","4","5","6","7","8","9","9e")

for ($bi = 0; $bi -lt $buckets.Count; $bi++) {
  $b = $buckets[$bi]
  $br = @($med | Where-Object { $_.bucket -eq $b })
  if ($br.Count -eq 0) { continue }
  $maxR = ($br | ForEach-Object { $_.ratio } | Measure-Object -Maximum).Maximum * 1.08
  $cx = $ML + ($bi % 3) * ($PW + 15); $cy = $MT + [int]($bi / 3) * ($PH + 30)
  $X = { param($v) $cx + 34 + ((LogX $v) + 1.5) / 4.0 * ($PW - 44) }
  $Y = { param($r) $cy + 8 + (1 - $r / $maxR) * ($PH - 30) }
  $parts +=  '<rect x=''{0}'' y=''{1}'' width=''{2}'' height=''{3}'' fill=''none'' stroke=''#999''/>' -f $cx, $cy, $PW, $PH
  $parts +=  '<text x=''{0}'' y=''{1}''>{2} files in bucket</text>' -f ($cx + 8), ($cy + 18), $b
  foreach ($gx in @(0.1, 1, 10, 100)) {
    $px = &$X $gx
    $parts +=  '<line x1=''{0}'' y1=''{1}'' x2=''{0}'' y2=''{2}'' stroke=''#eee''/>' -f $px, $cy, ($cy + $PH)
    $parts +=  '<text x=''{0}'' y=''{1}''>{2}</text>' -f $px, ($cy + $PH + 14), $gx
  }
  # per-file dots
  foreach ($r in ($rows | Where-Object { $_.bucket -eq $b })) {
    $col = if ($r.tool -eq "implode") { "#d62728" } elseif ($r.tool -eq "zstd") { "#1f77b4" } else { "#2ca02c" }
    $parts +=  '<circle cx=''{0}'' cy=''{1}'' r=''1.6'' fill=''{2}'' opacity=''0.45''/>' -f (&$X $r.comp_mbs), (&$Y $r.ratio), $col
  }
  # zstd median line
  $pts = @()
  foreach ($lv in $zord) {
    $m = $br | Where-Object { $_.tool -eq "zstd" -and $_.config -eq $lv }
    if ($m) { $pts += ('{0},{1}' -f (&$X $m.mbs), (&$Y $m.ratio)) }
  }
  $parts +=  '<polyline points=''{0}'' fill=''none'' stroke=''#1f77b4'' stroke-width=''2''/>' -f ($pts -join ' ')
  # xz median line
  $pts = @()
  foreach ($lv in $xord) {
    $m = $br | Where-Object { $_.tool -eq "xz" -and $_.config -eq $lv }
    if ($m) { $pts += ('{0},{1}' -f (&$X $m.mbs), (&$Y $m.ratio)) }
  }
  $parts +=  '<polyline points=''{0}'' fill=''none'' stroke=''#2ca02c'' stroke-width=''2''/>' -f ($pts -join ' ')
  # implode stars
  foreach ($m in @("fast", "balanced", "neutron")) {
    $r = $br | Where-Object { $_.tool -eq "implode" -and $_.config -eq $m }
    if ($r) {
      $px = &$X $r.mbs; $py = &$Y $r.ratio
      $parts +=  '<text x=''{0}'' y=''{1}'' fill=''#d62728'' font-size=''16'' text-anchor=''middle''>*</text>' -f $px, $py
      $parts +=  '<text x=''{0}'' y=''{1}'' fill=''#d62728''>{2}</text>' -f ($px + 4), ($py - 8), $m[0].ToString().ToUpper()
    }
  }
}
$parts +=  '<text x=''16'' y=''{0}''>red/implode F/B/N stars - blue=zstd 1..22 - green=xz 1..9e - dots=per-file cells</text>' -f ($H - 34)
$parts +=  '<text x=''16'' y=''{0}''>y=ratio (lower better), x=compress MB/s log. Small-file cells are spawn-dominated (~30ms); read crossings off 100KB+ files.</text>' -f ($H - 16)
$parts +=  '</svg>'
[System.IO.File]::WriteAllLines($Svg, $parts)
Write-Output ("SVG: " + $Svg)

# ---------- crossings: interpolate zstd medians per bucket ----------
Write-Output ""
Write-Output "## Crossings per content bucket (zstd-curve interpolation, medians)"
Write-Output "| bucket | mode | imp ratio @ imp MB/s | zstd ratio @ same speed | zstd speed @ same ratio | verdict |"
Write-Output "|---|---|---|---|---|---|"
foreach ($b in $buckets) {
  $z = @($med | Where-Object { $_.bucket -eq $b -and $_.tool -eq "zstd" } | Sort-Object { LogX($_.mbs) })
  if ($z.Count -lt 2) { continue }
  foreach ($m in @("fast", "balanced", "neutron")) {
    $im = $med | Where-Object { $_.bucket -eq $b -and $_.tool -eq "implode" -and $_.config -eq $m }
    if (-not $im) { continue }
    $lt = LogX($im.mbs)
    # zstd ratio at implode speed
    $rz = $null
    for ($i = 0; $i -lt $z.Count - 1; $i++) {
      $a = $z[$i]; $c = $z[$i + 1]
      $la = LogX($a.mbs); $lc = LogX($c.mbs)
      if (($lt -ge $lc -and $lt -le $la) -or ($lt -ge $la -and $lt -le $lc)) {
        $f = if ($lc -eq $la) { 0 } else { ($lt - $la) / ($lc - $la) }
        $rz = $a.ratio + $f * ($c.ratio - $a.ratio)
        break
      }
    }
    if ($null -eq $rz) { $rz = ($z | Sort-Object { [Math]::Abs((LogX($_.mbs)) - $lt) })[0].ratio }
    # zstd speed at implode ratio
    $zs = $z | Where-Object { $_.ratio -le $im.ratio } | Sort-Object mbs -Descending | Select-Object -First 1
    $tz = if ($zs) { "{0:F1}" -f $zs.mbs } else { "none" }
    $v = @()
    if ($im.ratio -lt $rz) { $v += "WIN-size" } else { $v += "lose-size" }
    if ($zs -and $im.mbs -gt $zs.mbs) { $v += "WIN-speed" } elseif ($zs) { $v += "lose-speed" } else { $v += "zstd-cannot-reach" }
    Write-Output ("| {0} | {1} | {2:F4} @ {3:F1} | {4:F4} | {5} | {6} |" -f $b, $m, $im.ratio, $im.mbs, $rz, $tz, ($v -join "+"))
  }
}

# ---------- size-bucket medians ----------
Write-Output ""
Write-Output "## Size-bucket medians (ratio / MB/s)"
Write-Output "| size | implode/F | implode/B | implode/N | zstd/3 | zstd/19 | xz/9e |"
Write-Output "|---|---|---|---|---|---|---|"
foreach ($sb in @("<10KB", "10-100KB", "100KB-1MB", ">1MB")) {
  $cells = @($rows | Where-Object {
    $n = [long]$_.size
    ($sb -eq "<10KB" -and $n -lt 10KB) -or ($sb -eq "10-100KB" -and $n -ge 10KB -and $n -lt 100KB) -or
    ($sb -eq "100KB-1MB" -and $n -ge 100KB -and $n -lt 1MB) -or ($sb -eq ">1MB" -and $n -ge 1MB)
  })
  $f = { param($t, $c) $x = @($cells | Where-Object { $_.tool -eq $t -and $_.config -eq $c }); if ($x.Count -eq 0) { return "-/-" }; "{0:F4}/{1:F1}" -f (($x | ForEach-Object { [double]$_.ratio } | Sort-Object)[[int]([int][Math]::Floor(($x.Count-1)/2))]), (($x | ForEach-Object { [double]$_.comp_mbs } | Sort-Object)[[int]([int][Math]::Floor(($x.Count-1)/2))]) }
  Write-Output ("| {0} | {1} | {2} | {3} | {4} | {5} | {6} |" -f $sb, (&$f "implode" "fast"), (&$f "implode" "balanced"), (&$f "implode" "neutron"), (&$f "zstd" "3"), (&$f "zstd" "19"), (&$f "xz" "9e"))
}
