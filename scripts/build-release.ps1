param()

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$profile = Join-Path $root "pgo\merged.profdata"
$oldFlags = $env:RUSTFLAGS
try {
    if (Test-Path $profile) {
        $env:RUSTFLAGS = "-Cprofile-use=$profile -Cllvm-args=-pgo-warn-missing-function"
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
