$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    cargo build -p photon-web --release
    cargo build -p implode-wasm --target wasm32-unknown-unknown --profile wasm-release
    if ($LASTEXITCODE -ne 0) { throw "wasm build failed" }
    Copy-Item -LiteralPath (Join-Path $root "target\wasm32-unknown-unknown\wasm-release\implode_wasm.wasm") `
        -Destination (Join-Path $PSScriptRoot "public\implode_wasm.wasm") -Force
    Write-Output "WASM decoder: $(Join-Path $PSScriptRoot 'public\implode_wasm.wasm')"
}
finally {
    Pop-Location
}
