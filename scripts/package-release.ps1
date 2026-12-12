<#
.SYNOPSIS
    Packages Amp-rs release artifacts for Windows x86_64:
      1. Standalone executable (no extraction required, GPL-3.0-only & notices embedded)
      2. Portable ZIP archive (amp-rs.exe + LICENSE + README.md)
      3. SHA256SUMS.txt checksum manifest

.EXAMPLE
    .\scripts\package-release.ps1 -Version v1.2.0
    .\scripts\package-release.ps1 -Version v1.2.0 -Build
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^v\d+\.\d+(\.\d+)?(-[0-9A-Za-z.-]+)?$')]
    [string]$Version,

    [switch]$Build
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot
try {
    if ($Build) {
        if (-not $env:LIBCLANG_PATH -and (Test-Path 'C:\Program Files\LLVM\bin')) {
            $env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin'
        }
        $asioSdk = ($env:TEMP -replace '\\', '/') + '/asio_sdk'
        if (-not $env:CXXFLAGS) {
            $env:CXXFLAGS = "-I$asioSdk"
        }
        if (-not $env:BINDGEN_EXTRA_CLANG_ARGS) {
            $env:BINDGEN_EXTRA_CLANG_ARGS = "-I$asioSdk"
        }

        Write-Host "Building release binary..."
        cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    }

    $srcExe = Join-Path $repoRoot 'target\release\amp-rs.exe'
    $licenseFile = Join-Path $repoRoot 'LICENSE'
    $readmeFile = Join-Path $repoRoot 'README.md'

    if (-not (Test-Path $srcExe)) {
        throw "Release binary not found at $srcExe. Run `cargo build --release` or pass -Build."
    }
    if (-not (Test-Path $licenseFile)) {
        throw "LICENSE file not found at $licenseFile."
    }

    $outDir = Join-Path $repoRoot "dist\release\$Version"
    $stageDir = Join-Path $outDir 'portable-stage'

    if (Test-Path $outDir) {
        Remove-Item -Recurse -Force $outDir
    }
    New-Item -ItemType Directory -Path $stageDir -Force | Out-Null

    $standaloneName = "amp-rs-$Version-windows-x86_64.exe"
    $zipName = "amp-rs-$Version-windows-x86_64.zip"
    $standalonePath = Join-Path $outDir $standaloneName
    $zipPath = Join-Path $outDir $zipName
    $checksumPath = Join-Path $outDir 'SHA256SUMS.txt'

    # 1. Standalone executable (no ZIP extraction required)
    Copy-Item -Path $srcExe -Destination $standalonePath

    # 2. Portable ZIP archive (amp-rs.exe + LICENSE + README.md)
    Copy-Item -Path $srcExe -Destination (Join-Path $stageDir 'amp-rs.exe')
    Copy-Item -Path $licenseFile -Destination (Join-Path $stageDir 'LICENSE')
    if (Test-Path $readmeFile) {
        Copy-Item -Path $readmeFile -Destination (Join-Path $stageDir 'README.md')
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $stageDir,
        $zipPath,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $false
    )
    Remove-Item -Recurse -Force $stageDir

    # 3. SHA-256 checksums
    $hashLines = @()
    foreach ($file in @($standalonePath, $zipPath)) {
        $hash = (Get-FileHash -Path $file -Algorithm SHA256).Hash.ToLowerInvariant()
        $leaf = Split-Path -Leaf $file
        $hashLines += "$hash  $leaf"
    }
    [System.IO.File]::WriteAllLines($checksumPath, $hashLines, (New-Object System.Text.UTF8Encoding($false)))

    Write-Host "Release artifacts created in: $outDir"
    Get-ChildItem -Path $outDir | Format-Table Name, Length -AutoSize
}
finally {
    Pop-Location
}
