# Tiered benchmark harness. Replaces the ad-hoc probe/curve loop for day-to-day work.
#
#   powershell -File scripts/bench.ps1 -Tier T0                     # smoke, < 1 min, size only
#   powershell -File scripts/bench.ps1 -Tier T1                     # dev, < 5 min, size only
#   powershell -File scripts/bench.ps1 -Tier T1 -Time                # + serial pinned timings
#   powershell -File scripts/bench.ps1 -Tier T2                      # full corpus, nightly/release
#
# Design (see docs/BENCH.md):
#   * tiers read pinned inputs only: corpus-pinned/slices/<tier> (T0/T1) or the structured
#     manifest + corpus-pinned/text (T2). Never corpus/, never %TEMP%.
#   * size cells are deterministic: run once, in parallel (cores-2), no pinning.
#   * time cells run serially, pinned to -CpuMask, only with -Time, only for cells that pass
#     the size gate (-GatePct).
#   * every cell is keyed (source signature, file sha, config) and cached in
#     bench-cache/results.csv, so an unchanged rerun prints the last numbers in seconds.
#   * rival (zstd/xz) cells are cached in bench-cache/rivals.json keyed by
#     sha256(file) + tool + version + level + flags. Measured once, reused forever.
#   * one table, delta vs the previous run, regressions flagged.
#
# Params worth knowing:
#   -Threads 1,4,8        one cell per thread count (default 1: the curve spine)
#   -ChunkMinMb 0,2,4,8   sweep IMPLODE_CHUNK_MIN_MB (0 = old behaviour, no floor)
#   -Configs fast@0,...   override the tier's config list
#   -IncludeNeutron       add neutron@2 to T0/T1 (slow, opt-in)
#   -Rebuild              cargo build --release in this repo before benching
#   -List                 print the cell set and exit
param(
  [Parameter(Mandatory = $true)][ValidateSet("T0", "T1", "T2")][string]$Tier,
  [switch]$IncludeNeutron,
  [switch]$Time,
  [int]$Runs = 0,
  # Comma-separated ints, not [int[]]: PowerShell's [int[]] cast reads "1,4,8" as the single
  # number 148 (commas are group separators in a culture parse), which silently collapses a
  # whole sweep into one config. Parsed by hand into $ThreadList / $FloorList below.
  [string]$Threads = "1",
  [string]$ChunkMinMb = "",
  [string]$Configs = "",
  [string]$Only = "",
  [string]$Tag = "",
  [int]$SliceMb = 0,
  [string]$Exe = "",
  [string]$DataRoot = "",
  [int]$CpuMask = 4,
  [int]$GatePct = 50,
  [switch]$TimeAll,
  [switch]$NoCache,
  [switch]$Rivals,
  [int]$RivalRuns = 3,
  [switch]$Rebuild,
  [switch]$Sync,
  [switch]$List
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $PSCommandPath
$Repo = Split-Path -Parent $ScriptDir
$Tiers = & (Join-Path $ScriptDir "bench_corpus.ps1")
$TierDef = $Tiers[$Tier]
if ($Runs -le 0) { $Runs = $TierDef.runs }
if ($Tag -eq "") { $Tag = ("{0}-{1}" -f $Tier, (Get-Date -Format "yyyyMMdd-HHmmss")) }

# Data root: the checkout that owns the corpus blobs. When this script runs from the
# isolated bench worktree (../implode-bench), the build and the binary come from that
# checkout but the data (and .tools) still live in the main one.
if ($DataRoot -eq "") {
  $probe = "corpus-pinned\structured\logs\apache.log"
  $cand = @($Repo, (Join-Path (Split-Path -Parent $Repo) "implode"))
  $DataRoot = $cand | Where-Object { Test-Path (Join-Path $_ $probe) } | Select-Object -First 1
  if (-not $DataRoot) { throw "no corpus data found near $Repo (expected $probe; pass -DataRoot)" }
}
$ToolsRoot = @($Repo, $DataRoot) | Where-Object { Test-Path (Join-Path $_ ".tools\zstd") } | Select-Object -First 1
$Zstd = if ($ToolsRoot) { Join-Path $ToolsRoot ".tools\zstd\zstd-v1.5.6-win64\zstd.exe" } else { $null }
$Xz = if ($ToolsRoot) { Join-Path $ToolsRoot ".tools\xz\bin_x86-64\xz.exe" } else { $null }
# The binary is the one built in *this* checkout: run the script from ../implode-bench to
# bench the isolated build (see docs/BENCH.md), or pass -Exe.
if ($Exe -eq "") { $Exe = Join-Path $Repo "target\release\implode.exe" }
# Caches live with the data, not with the build tree, so syncing the worktree never loses them.
$CacheDir = Join-Path $DataRoot "bench-cache"
$RivalsJson = Join-Path $CacheDir "rivals.json"
$ResultsCsv = Join-Path $CacheDir "results.csv"
$Work = Join-Path ([System.IO.Path]::GetTempPath()) ("bench-" + [System.Diagnostics.Process]::GetCurrentProcess().Id)
$SwTier = [System.Diagnostics.Stopwatch]::StartNew()

if ($Sync) {
  # Point the isolated build tree at the main checkout's current commit and rebuild there,
  # so timing runs never contend with a dev build in the main target dir (docs/BENCH.md).
  $old = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  $head = (& git -C $DataRoot rev-parse HEAD 2>&1 | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] } | Select-Object -First 1)
  Write-Host ("syncing {0} -> {1}" -f $Repo, $head)
  & git -C $Repo checkout --detach $head
  $code = $LASTEXITCODE
  $ErrorActionPreference = $old
  if ($code -ne 0) { throw "git checkout failed in $Repo" }
}
if ($Rebuild) {
  Write-Host "building release in $Repo ..."
  $old = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  & cargo build --release -p implode-cli --manifest-path (Join-Path $Repo "Cargo.toml")
  $code = $LASTEXITCODE
  $ErrorActionPreference = $old
  if ($code -ne 0) { throw "cargo build failed" }
}
if (-not (Test-Path $Exe)) { throw "missing $Exe (pass -Exe or -Rebuild)" }

function Median([double[]]$v) { $s = @($v | Sort-Object); return $s[[int]($s.Count / 2)] }
function Sha([string]$p) { return (Get-FileHash $p -Algorithm SHA256).Hash.ToLower() }
# Run a native command and return its stdout as text. Never throws on stderr output:
# with $ErrorActionPreference = "Stop" a native command writing to stderr becomes a
# terminating error, which is exactly what `git diff` warnings would do here.
function Native([string]$toolExe, [string[]]$a) {
  $old = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  try {
    $out = & $toolExe @a 2>&1
    return (($out | Where-Object { $_ -isnot [System.Management.Automation.ErrorRecord] }) -join "`n").Trim()
  } finally { $ErrorActionPreference = $old }
}
function ClassOf([string]$n) {
  if ($n -like "logs/*") { return "log" }
  if ($n -like "exe/*") { return "exe" }
  if ($n -like "text/*") { return "text" }
  switch -Regex ($n) {
    '\.csv$' { return "csv" }
    '\.json$' { return "json" }
    '\.sql$' { return "sql" }
    '\.dly$' { return "periodic" }
    default { return "other" }
  }
}
function NoSpace([string]$s, [string]$what) {
  if ($s -match '\s') { throw "$what contains a space, which this harness cannot quote: $s" }
  return $s
}

# ---------------------------------------------------------------------------------------
# 1. inputs (pinned manifests only)
# ---------------------------------------------------------------------------------------
$Files = @()
$SliceBytes = 0
if ($Tier -eq "T2") {
  $sman = Join-Path $DataRoot "corpus-pinned\structured\MANIFEST"
  foreach ($line in (Get-Content $sman)) {
    if ($line.StartsWith("#") -or $line.Trim() -eq "") { continue }
    $p = $line -split "`t"
    $full = Join-Path $DataRoot ("corpus-pinned/structured/" + ($p[1] -replace '/', '\'))
    if ((Sha $full) -ne $p[2]) { throw "MANIFEST MISMATCH: $($p[1])" }
    $Files += [pscustomobject]@{ name = $p[1]; split = $p[0]; path = $full; sha = $p[2]; cls = (ClassOf $p[1]) }
  }
  $tman = Join-Path $DataRoot "corpus-pinned\text\MANIFEST"
  if (-not (Test-Path $tman)) { throw "missing $tman (run scripts/make_slices.ps1)" }
  foreach ($line in (Get-Content $tman)) {
    if ($line.StartsWith("#") -or $line.Trim() -eq "") { continue }
    $p = $line -split "`t"
    $full = Join-Path $DataRoot ("corpus-pinned/" + ($p[0] -replace '/', '\'))
    if ((Sha $full) -ne $p[1]) { throw "TEXT MANIFEST MISMATCH: $($p[0])" }
    $Files += [pscustomobject]@{ name = $p[0]; split = "ref"; path = $full; sha = $p[1]; cls = (ClassOf $p[0]) }
  }
} else {
  $mb = if ($SliceMb -gt 0) { $SliceMb } else { $TierDef.slice_mb }
  $SliceBytes = $mb * 1MB
  $sman = Join-Path $DataRoot "corpus-pinned\slices\MANIFEST"
  if (-not (Test-Path $sman)) { throw "missing $sman (run scripts/make_slices.ps1)" }
  foreach ($line in (Get-Content $sman)) {
    if ($line.StartsWith("#") -or $line.Trim() -eq "") { continue }
    $p = $line -split "`t"
    if ($p[0] -ne $Tier) { continue }
    $full = Join-Path $DataRoot ("corpus-pinned/slices/" + $Tier.ToLower() + "/" + ($p[1] -replace '/', '__'))
    if ((Sha $full) -ne $p[2]) { throw "SLICE MANIFEST MISMATCH: $($p[1])" }
    if ([int]$p[3] -gt $SliceBytes) { throw "slice $($p[1]) is $($p[3]) bytes but -SliceMb $mb claims $SliceBytes (regenerate with make_slices.ps1)" }
    $Files += [pscustomobject]@{ name = $p[1]; split = "slice"; path = $full; sha = $p[2]; cls = (ClassOf $p[1]) }
  }
  if ($Files.Count -eq 0) { throw "no slice rows for tier $Tier" }
}
if ($Only -ne "") {
  $Files = @($Files | Where-Object { $_.name -like ("*" + $Only + "*") })
  if ($Files.Count -eq 0) { throw "no files match -Only '$Only'" }
}

# ---------------------------------------------------------------------------------------
# 2. cells
# ---------------------------------------------------------------------------------------
# Parse the list params by hand (see the note on [string]$Threads above): "" -> empty list,
# otherwise comma-separated ints, trimmed, blanks dropped.
$ThreadList = @($Threads -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne "" } | ForEach-Object { [int]$_ })
if ($ThreadList.Count -eq 0) { $ThreadList = @(1) }
$FloorList = @($ChunkMinMb -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne "" } | ForEach-Object { [int]$_ })
$cfgSpec = if ($Configs -ne "") { $Configs } else { $TierDef.configs }
$ImplodeCfgs = @()
foreach ($c in ($cfgSpec -split ',')) {
  $c = $c.Trim(); if ($c -eq "") { continue }
  $q = $c -split '@'
  $ImplodeCfgs += [pscustomobject]@{ mode = $q[0]; level = [int]$q[1] }
}
if ($IncludeNeutron -and -not ($ImplodeCfgs | Where-Object { $_.mode -eq "neutron" })) {
  $ImplodeCfgs += [pscustomobject]@{ mode = "neutron"; level = 2 }
}
$RivalCfgs = @()
foreach ($g in ($TierDef.rivals -split ';')) {
  $gp = $g -split ':'
  foreach ($l in ($gp[1] -split ',')) { $RivalCfgs += [pscustomobject]@{ tool = $gp[0]; level = $l.Trim() } }
}

$SrcSig = "unknown"
$rhead = (Native "git" @("-C", $Repo, "rev-parse", "HEAD"))
$rdirty = (Native "git" @("-C", $Repo, "status", "--porcelain", "--untracked-files=no"))
$rdiff = (Native "git" @("-C", $Repo, "diff", "HEAD"))
$rustc = (Native "rustc" @("--version"))
$exeLen = (Get-Item $Exe).Length
$sigText = "head=$rhead`ndirty=$rdirty`ndiff=$rdiff`nrustc=$rustc`nexe_len=$exeLen"
$md5 = [System.Security.Cryptography.MD5]::Create()
$SrcSig = ([System.BitConverter]::ToString($md5.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($sigText))) -replace '-', '').ToLower().Substring(0, 12)

$Cells = @()
foreach ($f in $Files) {
  foreach ($c in $ImplodeCfgs) {
    foreach ($t in $ThreadList) {
      $floors = if ($FloorList.Count -gt 0) { $FloorList } else { @(-1) }
      foreach ($fl in $floors) {
        $lbl = "implode:$($c.mode)@$($c.level)/j$t"
        if ($fl -ge 0) { $lbl += "/floor${fl}mb" }
        $Cells += [pscustomobject]@{
          file = $f.name; path = $f.path; sha = $f.sha; split = $f.split; cls = (ClassOf $f.name)
          tool = "implode"; mode = $c.mode; level = $c.level; threads = $t; floor = $fl; label = $lbl
        }
      }
    }
  }
}
$CellKeys = @{}
foreach ($c in $Cells) { $CellKeys["$($c.sha)|$($c.label)"] = $true }

# ---------------------------------------------------------------------------------------
# 3. caches
# ---------------------------------------------------------------------------------------
$RivalCache = [ordered]@{}
if ((Test-Path $RivalsJson) -and -not $Rivals) {
  $j = Get-Content $RivalsJson -Raw | ConvertFrom-Json
  if ($j.cells) { foreach ($p in $j.cells.PSObject.Properties) { $RivalCache[$p.Name] = $p.Value } }
}
$prev = @{}
$prevRun = ""
if ((Test-Path $ResultsCsv) -and -not $NoCache) {
  foreach ($row in (Import-Csv $ResultsCsv)) {
    # Keyed by tier too: the same file *name* is a 1 MiB slice in T0 and an 8 MiB slice in T1.
    $prev["$($row.tier)|$($row.file)|$($row.config)"] = $row
    if ($row.tier -eq $Tier -and $row.run -ne $Tag) { $prevRun = $row.run }
  }
}
$known = @{}
if ((Test-Path $ResultsCsv)) {
  # Keyed by the *content* hash, not the name: a slice and a full file share a name.
  foreach ($row in (Import-Csv $ResultsCsv)) { $known["$($row.srcsig)|$($row.file_sha)|$($row.config)"] = $row }
}

New-Item -ItemType Directory -Force $Work, $CacheDir | Out-Null

# ---------------------------------------------------------------------------------------
# helpers to run things
# ---------------------------------------------------------------------------------------
# Size-phase launcher: cmd redirection keeps the table clean and the exit code faithful.
function Start-Cell([string]$prefix, [string]$impExe, [string[]]$argList, [string]$so, [string]$se) {
  NoSpace $impExe "exe path" | Out-Null
  foreach ($a in $argList) { NoSpace $a "argument" | Out-Null }
  NoSpace $so "work path" | Out-Null
  NoSpace $se "work path" | Out-Null
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = "cmd.exe"
  $psi.Arguments = "/c " + $prefix + $impExe + " " + ($argList -join ' ') + " > " + $so + " 2> " + $se
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  return [System.Diagnostics.Process]::Start($psi)
}

# Timing-phase launcher: pinned, streams read, trace honoured.
function Invoke-Pinned([string]$toolExe, [string[]]$argList, [hashtable]$envs = $null) {
  $psi = New-Object System.Diagnostics.ProcessStartInfo
  $psi.FileName = $toolExe
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.Arguments = ($argList | ForEach-Object { if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ } }) -join ' '
  $psi.RedirectStandardOutput = $true
  $psi.RedirectStandardError = $true
  if ($envs) { foreach ($k in $envs.Keys) { $psi.EnvironmentVariables[$k] = [string]$envs[$k] } }
  $p = New-Object System.Diagnostics.Process
  $p.StartInfo = $psi
  $sw = [System.Diagnostics.Stopwatch]::StartNew()
  [void]$p.Start()
  if ($CpuMask -ne 0) { try { $p.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
  $out = $p.StandardOutput.ReadToEnd()
  $err = $p.StandardError.ReadToEnd()
  $p.WaitForExit()
  $sw.Stop()
  return [pscustomobject]@{ ms = $sw.Elapsed.TotalMilliseconds; exit = $p.ExitCode; out = $out; err = $err }
}

function TraceUs([string]$err, [string]$field) {
  $m = [regex]::Match($err, ("IMPLODE_TRACE[^\r\n]*?\b" + $field + "=(\d+)"))
  if ($m.Success) { return [int]$m.Groups[1].Value }
  $m2 = [regex]::Match($err, ("\b" + $field + "=(\d+)"))
  if ($m2.Success) { return [int]$m2.Groups[1].Value }
  return -1
}

# ---------------------------------------------------------------------------------------
# 4. rival cells (cached, measured once)
# ---------------------------------------------------------------------------------------
function RivalKey([string]$sha, [string]$tool, [string]$ver, [string]$level, [string]$flags) {
  return "$sha|$tool|$ver|$level|$flags"
}
$zstdVer = if (Test-Path $Zstd) { (Native $Zstd @("--version")) } else { "missing" }
$xzVer = if (Test-Path $Xz) { (Native $Xz @("--version")) } else { "missing" }

# Spawn + file-I/O floor for each rival, measured fresh every run on a 16 byte input. A rival
# cell's wall time is `floor + work`: without this line the table quietly credits implode for
# tens of ms of process start it never pays itself (implode also reports in-process `c_us`/`d_us`).
# The floor is the *minimum* of 5 runs, not the median: it is a lower bound, and process start
# on this machine is spiky (first call ~100 ms, steady state much less).
$tiny = Join-Path $Work "tiny.bin"
[System.IO.File]::WriteAllBytes($tiny, [byte[]](1..16))
function MinOf([double[]]$v) { return (@($v | Sort-Object)[0]) }
$SpawnFloor = [ordered]@{}
if (Test-Path $Zstd) {
  $cf = Join-Path $Work "tiny.zst"
  $c = @(); $d = @()
  for ($i = 0; $i -lt 5; $i++) {
    $c += (Invoke-Pinned $Zstd @("-q", "-T1", "-3", "-f", $tiny, "-o", $cf)).ms
    $d += (Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", (Join-Path $Work "tiny.z"))).ms
  }
  $SpawnFloor["zstd"] = [pscustomobject]@{ comp_ms = (MinOf $c); dec_ms = (MinOf $d) }
}
if (Test-Path $Xz) {
  $cfx = Join-Path $Work "tiny.xz"; $ofx = Join-Path $Work "tiny.xo"
  $c = @(); $d = @()
  for ($i = 0; $i -lt 5; $i++) {
    $t1 = [System.Diagnostics.Stopwatch]::StartNew()
    $px = [System.Diagnostics.Process]::Start((New-Object System.Diagnostics.ProcessStartInfo -Property @{ FileName = "cmd.exe"; Arguments = "/c $Xz -q -6 -c < $tiny > $cfx"; UseShellExecute = $false; CreateNoWindow = $true }))
    if ($CpuMask -ne 0) { try { $px.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
    $px.WaitForExit(); $t1.Stop(); $c += $t1.Elapsed.TotalMilliseconds
    $t2 = [System.Diagnostics.Stopwatch]::StartNew()
    $px2 = [System.Diagnostics.Process]::Start((New-Object System.Diagnostics.ProcessStartInfo -Property @{ FileName = "cmd.exe"; Arguments = "/c $Xz -q -d -c < $cfx > $ofx"; UseShellExecute = $false; CreateNoWindow = $true }))
    if ($CpuMask -ne 0) { try { $px2.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
    $px2.WaitForExit(); $t2.Stop(); $d += $t2.Elapsed.TotalMilliseconds
  }
  $SpawnFloor["xz"] = [pscustomobject]@{ comp_ms = (MinOf $c); dec_ms = (MinOf $d) }
}
$spawnLine = ($SpawnFloor.Keys | ForEach-Object { "{0} comp {1:F1}ms dec {2:F1}ms" -f $_, $SpawnFloor[$_].comp_ms, $SpawnFloor[$_].dec_ms }) -join '  |  '
$RivalRows = @()
$RivalTodo = 0
foreach ($f in $Files) {
  foreach ($c in $RivalCfgs) {
    $ver = if ($c.tool -eq "zstd") { $zstdVer } else { $xzVer }
    $flags = if ($c.tool -eq "zstd") { "-T1" } else { "-c" }
    $key = RivalKey $f.sha $c.tool $ver $c.level $flags
    if ((-not $RivalCache.Contains($key)) -or $Rivals) { $RivalTodo++ }
    $RivalRows += [pscustomobject]@{ file = $f.name; path = $f.path; sha = $f.sha; tool = $c.tool; level = $c.level; ver = $ver; flags = $flags; key = $key; cls = (ClassOf $f.name); split = $f.split }
  }
}
if ($RivalTodo -gt 0 -and -not $List) {
  Write-Host ("rival cache: {0} cells to measure (one-time)" -f $RivalTodo)
  foreach ($r in $RivalRows) {
    if ($RivalCache.Contains($r.key) -and -not $Rivals) { continue }
    if ($r.tool -eq "zstd") {
      if (-not (Test-Path $Zstd)) { throw "missing $Zstd" }
      $cf = Join-Path $Work "r.c"; $of = Join-Path $Work "r.o"
      $cms = @(); $dms = @(); $bytes = 0
      for ($i = 0; $i -lt $RivalRuns; $i++) {
        $res = Invoke-Pinned $Zstd @("-q", "-T1", "-$($r.level)", "-f", $r.path, "-o", $cf)
        if ($res.exit -ne 0) { throw "zstd failed on $($r.file): $($res.err)" }
        $bytes = (Get-Item $cf).Length
        $dms += (Invoke-Pinned $Zstd @("-q", "-d", "-T1", "-f", $cf, "-o", $of)).ms
        $cms += $res.ms
      }
      $RivalCache[$r.key] = [ordered]@{ bytes = $bytes; comp_ms = (Median $cms); dec_ms = (Median $dms); tool = "zstd"; level = "$($r.level)"; flags = $r.flags; machine = $env:COMPUTERNAME; at = (Get-Date -Format "yyyy-MM-dd HH:mm") }
    } else {
      if (-not (Test-Path $Xz)) { throw "missing $Xz" }
      $cf = Join-Path $Work "r.c"; $of = Join-Path $Work "r.o"
      NoSpace $cf "work path" | Out-Null; NoSpace $of "work path" | Out-Null
      NoSpace $r.path "corpus path" | Out-Null
      $cms = @(); $dms = @(); $bytes = 0
      for ($i = 0; $i -lt $RivalRuns; $i++) {
        $t = [System.Diagnostics.Stopwatch]::StartNew()
        $pp = [System.Diagnostics.Process]::Start((New-Object System.Diagnostics.ProcessStartInfo -Property @{ FileName = "cmd.exe"; Arguments = "/c $Xz -q -$($r.level) -c < $($r.path) > $cf"; UseShellExecute = $false; CreateNoWindow = $true }))
        if ($CpuMask -ne 0) { try { $pp.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
        $pp.WaitForExit(); $t.Stop()
        if ($pp.ExitCode -ne 0) { throw "xz failed on $($r.file) -$($r.level)" }
        $cms += $t.Elapsed.TotalMilliseconds
        $bytes = (Get-Item $cf).Length
        $t2 = [System.Diagnostics.Stopwatch]::StartNew()
        $pp2 = [System.Diagnostics.Process]::Start((New-Object System.Diagnostics.ProcessStartInfo -Property @{ FileName = "cmd.exe"; Arguments = "/c $Xz -q -d -c < $cf > $of"; UseShellExecute = $false; CreateNoWindow = $true }))
        if ($CpuMask -ne 0) { try { $pp2.ProcessorAffinity = [System.IntPtr]$CpuMask } catch {} }
        $pp2.WaitForExit(); $t2.Stop()
        if ($pp2.ExitCode -ne 0) { throw "xz -d failed on $($r.file) -$($r.level)" }
        $dms += $t2.Elapsed.TotalMilliseconds
      }
      $RivalCache[$r.key] = [ordered]@{ bytes = $bytes; comp_ms = (Median $cms); dec_ms = (Median $dms); tool = "xz"; level = "$($r.level)"; flags = "stdin"; machine = $env:COMPUTERNAME; at = (Get-Date -Format "yyyy-MM-dd HH:mm") }
    }
    Write-Host ("  rival {0,-30} {1} -{2}: {3} bytes, {4:F0}ms" -f $r.file, $r.tool, $r.level, $RivalCache[$r.key].bytes, $RivalCache[$r.key].comp_ms)
  }
  $meta = [ordered]@{ note = "rival results cached by sha256(file)+tool+version+level+flags"; zstd = $zstdVer; xz = $xzVer; machine = $env:COMPUTERNAME; updated = (Get-Date -Format "yyyy-MM-dd HH:mm") }
  $obj = [ordered]@{ meta = $meta; cells = $RivalCache }
  [System.IO.File]::WriteAllText($RivalsJson, ($obj | ConvertTo-Json -Depth 6))
  Write-Host ("rival cache written: {0} cells" -f $RivalCache.Count)
}

# ---------------------------------------------------------------------------------------
# 4b. dry run: what would this tier do?
# ---------------------------------------------------------------------------------------
if ($List) {
  Write-Host ("tier {0} ({1})  files {2}  srcsig {3}  slice {4}" -f $Tier, $TierDef.title, $Files.Count, $SrcSig, $(if ($SliceBytes) { "$([int]($SliceBytes/1MB)) MiB" } else { "full" }))
  $nTodo = 0
  foreach ($c in $Cells) {
    $st = if ($known.ContainsKey("$SrcSig|$($c.sha)|$($c.label)")) { "cached" } else { $nTodo++; "todo" }
    Write-Host ("  {0,-34} {1,-28} slice={2,9} {3}" -f $c.file, $c.label, (Get-Item $c.path).Length, $st)
  }
  Write-Host ("implode cells to measure: {0} of {1}" -f $nTodo, $Cells.Count)
  foreach ($f in $Files) {
    $out = @()
    foreach ($rc in $RivalCfgs) {
      $ver = if ($rc.tool -eq "zstd") { $zstdVer } else { $xzVer }
      $flags = if ($rc.tool -eq "zstd") { "-T1" } else { "-c" }
      $key = RivalKey $f.sha $rc.tool $ver $rc.level $flags
      $b = if ($RivalCache.Contains($key)) { "$($RivalCache[$key].bytes)" } else { "uncached" }
      $out += ("{0}:{1}={2}" -f $rc.tool, $rc.level, $b)
    }
    Write-Host ("  rival {0,-28} {1}" -f $f.name, ($out -join ' '))
  }
  exit 0
}

# ---------------------------------------------------------------------------------------
# 5. size phase (parallel, one run, deterministic)
# ---------------------------------------------------------------------------------------
$Need = @()
foreach ($c in $Cells) {
  $k = "$SrcSig|$($c.sha)|$($c.label)"
  if ($known.ContainsKey($k) -and -not $NoCache) { continue }
  $Need += $c
}
$Rows = [ordered]@{}
foreach ($c in $Cells) {
  $k = "$SrcSig|$($c.sha)|$($c.label)"
  if ($known.ContainsKey($k) -and -not $NoCache) {
    $r = $known[$k]
    $Rows["$($c.file)|$($c.label)"] = [pscustomobject]@{ source = "cache"; bytes = [int]$r.bytes; comp_ms = $r.comp_ms; dec_ms = $r.dec_ms; comp_us = $r.comp_us; dec_us = $r.dec_us; ok = $true }
  }
}
if ($Need.Count -gt 0) {
  $Par = [Math]::Max(1, [int]$env:NUMBER_OF_PROCESSORS - 2)
  Write-Host ("size phase: {0} cells, {1} at a time" -f $Need.Count, $Par)
  for ($i = 0; $i -lt $Need.Count; $i += $Par) {
    $batch = @($Need[$i..([Math]::Min($i + $Par - 1, $Need.Count - 1))])
    $procs = @()
    foreach ($c in $batch) {
      $id = ($c.label -replace '[^A-Za-z0-9]', '_') + "_" + ($c.file -replace '[^A-Za-z0-9]', '_')
      $so = Join-Path $Work ($id + ".out"); $se = Join-Path $Work ($id + ".err")
      $cf = Join-Path $Work ($id + ".vdx")
      $prefix = ""
      # 0 means "no floor" (the old behaviour); the binary's env override wins over its default.
      if ($c.floor -ge 0) { $prefix = "set `"IMPLODE_CHUNK_MIN_MB=$($c.floor)`" && " }
      $cellArgs = @("compress", $c.path, "-o", $cf, "-m", $c.mode, "-l", "$($c.level)", "--dict", "none", "-j", "$($c.threads)", "--no-verify")
      $p = Start-Cell $prefix $Exe $cellArgs $so $se
      $procs += [pscustomobject]@{ cell = $c; proc = $p; cf = $cf; se = $se; so = $so }
    }
    foreach ($pr in $procs) {
      $pr.proc.WaitForExit()
      $c = $pr.cell
      if ($pr.proc.ExitCode -ne 0) {
        $msg = if (Test-Path $pr.se) { (Get-Content $pr.se -Raw) } else { "" }
        throw "cell failed ($($c.file) $($c.label)): $msg"
      }
      $bytes = (Get-Item $pr.cf).Length
      $Rows["$($c.file)|$($c.label)"] = [pscustomobject]@{ source = "measured"; bytes = $bytes; comp_ms = ""; dec_ms = ""; comp_us = ""; dec_us = ""; ok = $true }
      Remove-Item $pr.cf -ErrorAction SilentlyContinue
    }
  }
}

# ---------------------------------------------------------------------------------------
# 6. time phase (serial, pinned; only cells passing the size gate; only with -Time)
# ---------------------------------------------------------------------------------------
if ($Time) {
  $best = @{}
  $gated = 0
  foreach ($c in $Cells) {
    $b = $Rows["$($c.file)|$($c.label)"].bytes
    if (-not $best.ContainsKey($c.file) -or $b -lt $best[$c.file]) { $best[$c.file] = $b }
  }
  $todo = @()
  foreach ($c in $Cells) {
    $r = $Rows["$($c.file)|$($c.label)"]
    if ($r.source -eq "cache" -and $r.comp_ms -ne "") { continue }
    if (-not $TimeAll) {
      $lim = $best[$c.file] * (1 + $GatePct / 100.0)
      if ($r.bytes -gt $lim) {
        $gated++
        if ($gated -le 8) { Write-Host ("  gate: skipping {0} {1} ({2} bytes > {3:F0} = best+{4}%)" -f $c.file, $c.label, $r.bytes, $lim, $GatePct) }
        continue
      }
    }
    $todo += $c
  }
  Write-Host ("time phase: {0} cells x {1} runs, pinned to 0x{2:x}  (size gate -GatePct {3} skipped {4})" -f $todo.Count, $Runs, $CpuMask, $GatePct, $gated)
  foreach ($c in $todo) {
    $cf = Join-Path $Work "t.vdx"; $of = Join-Path $Work "t.out"
    $cms = @(); $dms = @(); $cus = @(); $dus = @(); $bytes = 0
    for ($i = 0; $i -lt $Runs; $i++) {
      $envs = @{ IMPLODE_TRACE = "1" }
      if ($c.floor -ge 0) { $envs["IMPLODE_CHUNK_MIN_MB"] = "$($c.floor)" } 
      $r = Invoke-Pinned $Exe @("compress", $c.path, "-o", $cf, "-m", $c.mode, "-l", "$($c.level)", "--dict", "none", "-j", "$($c.threads)", "--no-verify") $envs
      if ($r.exit -ne 0) { throw "compress failed ($($c.file) $($c.label)): $($r.err)" }
      $bytes = (Get-Item $cf).Length
      $cms += $r.ms
      $u = TraceUs $r.err "comp_us"; if ($u -ge 0) { $cus += $u }
      $r2 = Invoke-Pinned $Exe @("decompress", $cf, "-o", $of, "-j", "$($c.threads)") $envs
      if ($r2.exit -ne 0) { throw "decompress failed ($($c.file) $($c.label)): $($r2.err)" }
      $dms += $r2.ms
      $u2 = TraceUs $r2.err "dec_us"; if ($u2 -ge 0) { $dus += $u2 }
      if ($i -eq 0 -and (Sha $of) -ne $c.sha) { throw "ROUNDTRIP MISMATCH: $($c.file) $($c.label)" }
    }
    $Rows["$($c.file)|$($c.label)"] = [pscustomobject]@{
      source = "timed"; bytes = $bytes; comp_ms = (Median $cms); dec_ms = (Median $dms)
      comp_us = $(if ($cus.Count) { Median $cus } else { "" }); dec_us = $(if ($dus.Count) { Median $dus } else { "" }); ok = $true
    }
    Write-Host ("  {0,-34} {1,-26} {2,10} bytes  comp {3,8:F1}ms  dec {4,7:F1}ms" -f $c.file, $c.label, $bytes, (Median $cms), (Median $dms))
  }
}

# ---------------------------------------------------------------------------------------
# 7. one table + deltas vs the previous run
# ---------------------------------------------------------------------------------------
$order = @{}
$i = 0
foreach ($f in $Files) { foreach ($c in $Cells) { if ($c.file -eq $f.name -and -not $order.ContainsKey($c.label)) { $order[$c.label] = $i; $i++ } } }
$labels = @($Cells | ForEach-Object { $_.label } | Select-Object -Unique | Sort-Object { $order[$_] })

Write-Host ""
Write-Host ("=== {0} : {1} ({2}) ===" -f $Tag, $TierDef.title, $Tier)
$cfgLine = (($ImplodeCfgs | ForEach-Object { "$($_.mode)@$($_.level)" }) -join ', ')
Write-Host ("exe {0} ({1} bytes)  srcsig {2}  configs {3}  threads {4}  floors {5}  files {6}" -f $Exe, $exeLen, $SrcSig, $cfgLine, ($ThreadList -join ','), $(if ($FloorList.Count) { ($FloorList -join ',') } else { "default" }), $Files.Count)
if ($SliceBytes -gt 0) {
  Write-Host ("slice {0} MiB per file  [SIZE RESULTS ARE SLICE-ONLY: not comparable with full-file cells]" -f [int]($SliceBytes / 1MB))
  if ($SliceBytes -le 4MB) { Write-Host "WARNING: slices <= 4 MiB == PARALLEL_THRESHOLD: -jN cannot chunk, chunking results are meaningless" }
}
if ($prevRun -eq "") { Write-Host "no previous run in bench-cache/results.csv: nothing to diff against" }
else { Write-Host ("diff vs run '{0}'" -f $prevRun) }
if ($Time) { Write-Host "timings: c_ms/d_ms are process wall (spawn floor in the context table below); c_us/d_us are in-process (implode only)" }

$hdr = "{0,-30} {1,-8} {2,-24} {3,11} {4,8} {5,10} {6,9} {7,-10} {8,7} {9,7} {10,7} {11,7} {12,6}"
Write-Host ""
Write-Host ($hdr -f "file", "class", "config", "bytes", "ratio", "d_bytes", "d_%", "flag", "c_ms", "d_ms", "c_us", "d_us", "src")
$regress = 0
$classAgg = @{}
foreach ($f in $Files) {
  foreach ($lbl in $labels) {
    $key = "$($f.name)|$lbl"
    if (-not $Rows.Contains($key)) { continue }
    $r = $Rows[$key]
    $ratio = $r.bytes / (Get-Item $f.path).Length
    $db = ""; $dp = ""; $flag = ""
    $pk = "$Tier|$($f.name)|$lbl"
    if ($prev.ContainsKey($pk)) {
      if ([int]$prev[$pk].slice_bytes -ne (Get-Item $f.path).Length) { $flag = "INPUT-CHANGED" }
      $d = $r.bytes - [int]$prev[$pk].bytes
      if ($d -ne 0) {
        $db = $d; $dp = ("{0:F2}" -f (100.0 * $d / [int]$prev[$pk].bytes))
        if ($d -gt 0) { $flag = "REGRESS"; $regress++ } elseif ($flag -eq "") { $flag = "better" }
      } else { $db = "0"; $dp = "0.00" }
    }
    Write-Host ("{0,-30} {1,-8} {2,-24} {3,11} {4,8:F4} {5,10} {6,9} {7,-10} {8,7} {9,7} {10,7} {11,7} {12,6}" -f `
        $f.name, $f.cls, $lbl, $r.bytes, $ratio, $db, $dp, $flag, $r.comp_ms, $r.dec_ms, $r.comp_us, $r.dec_us, $r.source)
    if ($lbl -eq $labels[0]) {
      if (-not $classAgg.ContainsKey($f.cls)) { $classAgg[$f.cls] = @{ n = 0; ratio = 0.0 } }
      $classAgg[$f.cls].n++; $classAgg[$f.cls].ratio += $ratio
    }
  }
}
Write-Host ""
if ($classAgg.Count -gt 0) {
  $parts = foreach ($k in ($classAgg.Keys | Sort-Object)) { ("{0} {1:F4}" -f $k, ($classAgg[$k].ratio / $classAgg[$k].n)) }
  Write-Host ("mean ratio [{0}]: {1}" -f $labels[0], ($parts -join '  '))
}
foreach ($lbl in $labels) {
  $tot = 0; $n = 0
  foreach ($f in $Files) { $k = "$($f.name)|$lbl"; if ($Rows.Contains($k)) { $tot += $Rows[$k].bytes; $n++ } }
  if ($n -gt 0) { Write-Host ("total {0,-24} {1,12} bytes over {2} files" -f $lbl, $tot, $n) }
}
if ($prevRun -ne "") { Write-Host ("regressions vs previous run: {0}" -f $regress) }

# ---------------------------------------------------------------------------------------
# 7b. context: every candidate on the same aggregate axes, rivals included
# ---------------------------------------------------------------------------------------
# The per-file table above is the A/B view. This is the ratio-vs-time view: is the config
# we changed still non-dominated, and by whom? Sizes and times are summed over the files in
# this run, so the columns are comparable between configs (not across runs with other file
# sets). Compute time only exists when -Time ran; rival rows are always from the cache.
$Agg = [ordered]@{}
function Add-Agg([string]$lbl, [long]$bytes, [long]$orig, [double]$cms, [double]$dms, [int]$cn, [int]$dn) {
  if (-not $Agg.Contains($lbl)) { $Agg[$lbl] = [pscustomobject]@{ label = $lbl; bytes = 0L; orig = 0L; comp_ms = 0.0; dec_ms = 0.0; cn = 0; dn = 0 } }
  $a = $Agg[$lbl]
  $a.bytes += $bytes; $a.orig += $orig
  if ($cn -gt 0) { $a.comp_ms += $cms; $a.cn += $cn }
  if ($dn -gt 0) { $a.dec_ms += $dms; $a.dn += $dn }
}
foreach ($f in $Files) {
  $osz = (Get-Item $f.path).Length
  foreach ($lbl in $labels) {
    $k = "$($f.name)|$lbl"
    if (-not $Rows.Contains($k)) { continue }
    $r = $Rows[$k]
    $cm = if ($r.comp_ms -ne "") { [double]$r.comp_ms } else { 0.0 }
    $dm = if ($r.dec_ms -ne "") { [double]$r.dec_ms } else { 0.0 }
    Add-Agg $lbl $r.bytes $osz $cm $dm $(if ($r.comp_ms -ne "") { 1 } else { 0 }) $(if ($r.dec_ms -ne "") { 1 } else { 0 })
  }
  foreach ($rc in $RivalCfgs) {
    $ver = if ($rc.tool -eq "zstd") { $zstdVer } else { $xzVer }
    $flags = if ($rc.tool -eq "zstd") { "-T1" } else { "-c" }
    $key = RivalKey $f.sha $rc.tool $ver $rc.level $flags
    if (-not $RivalCache.Contains($key)) { continue }
    $v = $RivalCache[$key]
    Add-Agg ("$($rc.tool):$($rc.level)") $v.bytes $osz ([double]$v.comp_ms) ([double]$v.dec_ms) 1 1
  }
}
$AggList = @($Agg.Values)
Write-Host ""
Write-Host "=== context: aggregate over the $($Files.Count) files in this run ==="
Write-Host ("spawn floor (16 B input): {0}" -f $spawnLine)
Write-Host ("{0,-24} {1,8} {2,12} {3,9} {4,9} {5,-12} {6,-12}" -f "config", "mean", "total bytes", "enc ms", "dec ms", "size+enc", "size+dec")
$cnt = 0
foreach ($a in ($AggList | Sort-Object bytes)) {
  if ($a.cn -eq 0) { continue } # timing not measured for anything: no frontier to draw
  $cnt++
}
foreach ($a in ($AggList | Sort-Object bytes)) {
  $mean = if ($a.orig -gt 0) { $a.bytes / $a.orig } else { 0 }
  $domE = ""; $domD = ""
  if ($cnt -gt 0) {
    foreach ($b in $AggList) {
      if ($b.label -eq $a.label) { continue }
      if ($b.bytes -le $a.bytes -and $b.cn -gt 0 -and $a.cn -gt 0 -and ($b.comp_ms / [Math]::Max(1, $b.cn)) -le ($a.comp_ms / [Math]::Max(1, $a.cn)) -and ($b.bytes -lt $a.bytes -or ($b.comp_ms / [Math]::Max(1, $b.cn)) -lt ($a.comp_ms / [Math]::Max(1, $a.cn)))) { $domE = $b.label; break }
    }
    foreach ($b in $AggList) {
      if ($b.label -eq $a.label) { continue }
      if ($b.bytes -le $a.bytes -and $b.dn -gt 0 -and $a.dn -gt 0 -and ($b.dec_ms / [Math]::Max(1, $b.dn)) -le ($a.dec_ms / [Math]::Max(1, $a.dn)) -and ($b.bytes -lt $a.bytes -or ($b.dec_ms / [Math]::Max(1, $b.dn)) -lt ($a.dec_ms / [Math]::Max(1, $a.dn)))) { $domD = $b.label; break }
    }
  }
  Write-Host ("{0,-24} {1,8:F4} {2,12} {3,9} {4,9} {5,-12} {6,-12}" -f `
      $a.label, $mean, $a.bytes, `
      $(if ($a.cn -gt 0) { "{0:F0}" -f ($a.comp_ms / $a.cn) } else { "-" }), `
      $(if ($a.dn -gt 0) { "{0:F0}" -f ($a.dec_ms / $a.dn) } else { "-" }), `
      $(if ($domE) { "by $domE" } else { "" }), $(if ($domD) { "by $domD" } else { "" }))
}

# ---------------------------------------------------------------------------------------
# 8. append this run to the cache
# ---------------------------------------------------------------------------------------
if (-not $NoCache) {
  if (-not (Test-Path $ResultsCsv)) {
    [System.IO.File]::WriteAllText($ResultsCsv, "run,tier,file,file_sha,class,config,threads,floor_mb,slice_bytes,bytes,ratio,comp_ms,dec_ms,comp_us,dec_us,srcsig,source`r`n")
  }
  $sb = New-Object System.Text.StringBuilder
  foreach ($c in $Cells) {
    $k = "$($c.file)|$($c.label)"
    if (-not $Rows.Contains($k)) { continue }
    $r = $Rows[$k]
    $ratio = ("{0:F6}" -f ($r.bytes / (Get-Item $c.path).Length))
    [void]$sb.AppendLine(("{0},{1},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11},{12},{13},{14},{15},{16}" -f `
          $Tag, $Tier, $c.file, $c.sha, $c.cls, $c.label, $c.threads, $c.floor, (Get-Item $c.path).Length, $r.bytes, $ratio, `
          $r.comp_ms, $r.dec_ms, $r.comp_us, $r.dec_us, $SrcSig, $r.source))
  }
  [System.IO.File]::AppendAllText($ResultsCsv, $sb.ToString())
  Write-Host ("results appended: {0} rows -> bench-cache/results.csv" -f $Cells.Count)
}

$SwTier.Stop()
Write-Host ""
Write-Host ("WALL {0} {1}: {2:F1} s   (time phase: {3})" -f $Tier, $(if ($Time) { "with -Time" } else { "size only" }), $SwTier.Elapsed.TotalSeconds, $(if ($Time) { "on" } else { "off" }))
Write-Host DONE
