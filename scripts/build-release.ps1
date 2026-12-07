param()

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$profile = Join-Path $root "bench/pgo\merged.profdata"
$oldFlags = $env:RUSTFLAGS
try {
    if (Test-Path $profile) {
        $env:RUSTFLAGS = "-Cprofile-use=$profile"
    }
    Push-Location $root
    try {
        cargo build --release -p implode-cli
        if ($LASTEXITCODE -ne 0) { throw "implode-cli build failed" }
    }
    finally {
        Pop-Location
    }
}
finally {
    $env:RUSTFLAGS = $oldFlags
}
