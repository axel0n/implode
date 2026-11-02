param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Implode"),
    [switch]$NoPath
)

$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot
Push-Location $root
try {
    cargo build --release -p implode-cli
    if ($LASTEXITCODE -ne 0) { throw "implode-cli build failed" }
    $bin = Join-Path $InstallDir "bin"
    New-Item -ItemType Directory -Path $bin -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $root "target\release\implode.exe") `
        -Destination (Join-Path $bin "implode.exe") -Force
    Write-Output "Installed: $(Join-Path $bin 'implode.exe')"

    if (-not $NoPath) {
        $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $parts = @($userPath -split ';' | Where-Object { $_ })
        if ($parts -notcontains $bin) {
            [Environment]::SetEnvironmentVariable(
                "Path",
                (($parts + $bin) -join ';'),
                "User"
            )
            Write-Output "Added to user PATH: $bin"
            Write-Output "Open a new terminal, then run: implode --help"
        } else {
            Write-Output "Already on user PATH: $bin"
        }
    }
}
finally {
    Pop-Location
}
