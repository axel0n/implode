param(
    [string]$OutputDirectory = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $root "dist" }
$package = Join-Path $root "npm\implode-cli"

Push-Location $root
try {
    cargo build --release -p implode-cli
    if ($LASTEXITCODE -ne 0) { throw "implode-cli build failed" }
    Copy-Item -LiteralPath (Join-Path $root "target\release\implode.exe") `
        -Destination (Join-Path $package "implode.exe") -Force
    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    Push-Location $package
    try {
        npm.cmd pack --pack-destination $OutputDirectory
        if ($LASTEXITCODE -ne 0) { throw "npm pack failed" }
    }
    finally {
        Pop-Location
    }
    $tarball = Get-ChildItem -LiteralPath $OutputDirectory -Filter "implode-cli-*.tgz" |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    Write-Output "Packaged: $($tarball.FullName)"
    Write-Output "Install locally: npm install -g `"$($tarball.FullName)`""
}
finally {
    Pop-Location
}
