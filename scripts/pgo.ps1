param([string]$Corpus = "")
$ErrorActionPreference = "Continue"

$Root = Split-Path -Parent (Split-Path -Parent $PSCommandPath)
Set-Location $Root
if (-not $Corpus) { $Corpus = Join-Path $Root "bench/corpus-pinned" }

$suite = @(
    "structured/appliances-energy.csv", "structured/chinook.sql", "structured/ghcn-centralpark.dly",
    "structured/github-2012-01-01-0.json", "structured/iem-nyc-2023.csv", "structured/owid-co2.csv",
    "structured/owid-energy.csv",
    "structured/exe/edgehtml.dll", "structured/exe/git.elf", "structured/exe/notepad.exe",
    "structured/exe/windows-ui-xaml.dll",
    "structured/logs/android.log", "structured/logs/apache.log", "structured/logs/hdfs.log",
    "structured/logs/linux.log", "structured/logs/mac.log", "structured/logs/openssh.log",
    "structured/logs/proxifier.log", "structured/logs/zookeeper.log",
    "text/dictsrctext.bin", "text/enwik8-10m.bin", "text/sourcetree.tar"
) | ForEach-Object { Join-Path $Corpus $_ }
foreach ($f in $suite) { if (-not (Test-Path $f)) { throw "missing corpus file: $f (pass -Corpus)" } }
$sub = @("github-2012-01-01-0.json", "iem-nyc-2023.csv", "apache.log", "git.elf", "sourcetree.tar", "chinook.sql") |
    ForEach-Object { $n = $_; $suite | Where-Object { $_.EndsWith($n) } }
$train = @()
foreach ($f in $suite) { $train += , @($f, "neutron", 3) }
foreach ($f in $sub) { $train += , @($f, "fast", 1); $train += , @($f, "balanced", 1) }
foreach ($f in ($sub | Where-Object { $_.EndsWith("chinook.sql") -or $_.EndsWith("sourcetree.tar") })) { $train += , @($f, "hadron", 1) }

$rawDir = Join-Path ([IO.Path]::GetTempPath()) "implode-pgo-raw"
Remove-Item -Recurse -Force $rawDir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $rawDir | Out-Null

$env:CARGO_INCREMENTAL = "0"
$env:RUSTFLAGS = "-Cprofile-generate=$rawDir"
Write-Output "[pgo] instrumented build..."
cargo build --release -p implode-cli 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw "instrumented build failed" }

$bin = Join-Path $Root "target/release/implode.exe"
$env:LLVM_PROFILE_FILE = Join-Path $rawDir "run-%p.profraw"
$tmp = Join-Path ([IO.Path]::GetTempPath()) "pgo_train.vdx"
$tmpOut = Join-Path ([IO.Path]::GetTempPath()) "pgo_train.out"
foreach ($t in $train) {
    Write-Output ("[pgo] {0} {1}" -f $t[1], (Split-Path -Leaf $t[0]))
    & $bin compress $t[0] -o $tmp -m $t[1] --no-verify -f >$null 2>$null
    if ($LASTEXITCODE -ne 0) { throw ("training compress failed: " + $t[0]) }
    for ($i = 0; $i -lt $t[2]; $i++) {
        & $bin decompress $tmp -o $tmpOut -f >$null 2>$null
        if ($LASTEXITCODE -ne 0) { throw ("training decompress failed: " + $t[0]) }
    }
    Remove-Item $tmp, $tmpOut -ErrorAction SilentlyContinue
}
Remove-Item Env:\LLVM_PROFILE_FILE -ErrorAction SilentlyContinue
Write-Output "[pgo] training done."

$profdata = Get-Command llvm-profdata -ErrorAction SilentlyContinue
if (-not $profdata) {
    $tc = rustc --print sysroot
    $profdata = Join-Path $tc "lib/rustlib/x86_64-pc-windows-msvc/bin/llvm-profdata.exe"
}
$rawFiles = Get-ChildItem -Recurse -Path $rawDir -Include *.profraw -ErrorAction SilentlyContinue
Write-Output ("[pgo] merging {0} raw profiles..." -f $rawFiles.Count)
$merged = Join-Path $Root "bench/pgo/merged.profdata"
New-Item -ItemType Directory -Force -Path (Split-Path -Parent $merged) | Out-Null
$good = @()
foreach ($f in $rawFiles) {
    $one = Join-Path ([IO.Path]::GetTempPath()) ("pgo_one_" + $f.Name + ".profdata")
    & $profdata merge -o $one $f.FullName 2>$null
    if ($LASTEXITCODE -eq 0) { $good += $one } else { Write-Output ("[pgo] skipping corrupt profile: " + $f.Name) }
}
if ($good.Count -eq 0) { throw "no usable profiles" }
& $profdata merge -o $merged $good
if ($LASTEXITCODE -ne 0) { throw "profile merge failed" }
Remove-Item $good -ErrorAction SilentlyContinue
Write-Output ("[pgo] merged {0} profiles -> {1} ({2} bytes)" -f $good.Count, $merged, (Get-Item $merged).Length)

$env:RUSTFLAGS = "-Cprofile-use=$merged"
Write-Output "[pgo] optimized build..."
cargo build --release -p implode-cli 2>&1 | Out-Null
if ($LASTEXITCODE -ne 0) { throw "optimized build failed" }
$env:RUSTFLAGS = ""
$env:CARGO_INCREMENTAL = ""
Write-Output "[pgo] done."
