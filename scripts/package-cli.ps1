param(
    [string]$OutputDirectory = ""
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
if (-not $OutputDirectory) { $OutputDirectory = Join-Path $root "dist" }
Push-Location $root
try {
    $versionLine = Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^version = "([^"]+)"' |
        Select-Object -First 1
    if (-not $versionLine) { throw "workspace version not found" }
    $version = $versionLine.Matches[0].Groups[1].Value
    cargo build --release -p implode-cli
    if ($LASTEXITCODE -ne 0) { throw "implode-cli build failed" }

    $stage = Join-Path ([IO.Path]::GetTempPath()) ("implode-cli-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Path $stage -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $root "target\release\implode.exe") `
        -Destination (Join-Path $stage "implode.exe") -Force
    Copy-Item -LiteralPath (Join-Path $root "README.md") -Destination $stage -Force
    Copy-Item -LiteralPath (Join-Path $root "docs\FORMAT.md") -Destination $stage -Force
    Copy-Item -LiteralPath (Join-Path $root "CHANGELOG.md") -Destination $stage -Force

    New-Item -ItemType Directory -Path $OutputDirectory -Force | Out-Null
    $name = "implode-cli-$version-x86_64-pc-windows-msvc"
    $zip = Join-Path $OutputDirectory "$name.zip"
    Remove-Item -LiteralPath $zip -Force -ErrorAction SilentlyContinue
    Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $zip).Hash.ToLowerInvariant()
    "$hash  $(Split-Path $zip -Leaf)" | Set-Content -LiteralPath "$zip.sha256" -Encoding ASCII
    Remove-Item -LiteralPath $stage -Recurse -Force
    Write-Output "Packaged: $zip"
    Write-Output "SHA256: $hash"
}
finally {
    Pop-Location
}
