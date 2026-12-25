# Build the NBDigital Windows executables and package them into dist\.
# Run from anywhere:  powershell -ExecutionPolicy Bypass -File scripts\build-windows.ps1
[CmdletBinding()]
param(
    [switch]$Test,
    [switch]$NoZip
)

$ErrorActionPreference = "Stop"
# Statically link the MSVC runtime so the .exe files are portable.
$env:RUSTFLAGS = (($env:RUSTFLAGS, "-C target-feature=+crt-static") | Where-Object { $_ }) -join " "
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "Rust/Cargo was not found. Install it from https://rustup.rs and reopen the terminal."
    }

    if ($Test) {
        cargo test --release
        if ($LASTEXITCODE -ne 0) { throw "cargo test failed" }
    }

    cargo build --release --bins
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

    $versionLine = Select-String -Path Cargo.toml -Pattern '(?m)^version\s*=\s*"([^"]+)"'
    $version = $versionLine.Matches[0].Groups[1].Value
    $name = "nbdigital-$version-windows-x64"
    $dir = Join-Path "dist" $name
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null

    foreach ($bin in @("nbd-tx", "nbd-rx", "nbd-bridge")) {
        Copy-Item (Join-Path "target\release" "$bin.exe") $dir
    }
    Copy-Item README.md $dir

    if (-not $NoZip) {
        $zip = Join-Path "dist" "$name.zip"
        if (Test-Path $zip) { Remove-Item -Force $zip }
        Compress-Archive -Path (Join-Path $dir "*") -DestinationPath $zip
        Write-Host "Windows package: $zip"
    }
    Write-Host "Folder: $dir"
} finally {
    Pop-Location
}
