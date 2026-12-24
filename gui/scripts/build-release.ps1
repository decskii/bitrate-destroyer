# Build optimized release binaries and generate SHA256SUMS.txt for GitHub Releases.
$ErrorActionPreference = "Stop"

$guiRoot = Split-Path -Parent $PSScriptRoot
Push-Location $guiRoot
try {
    cargo build --release --locked --workspace
    $outDir = Join-Path $guiRoot "target\release"
    $bins = @(
        "bitrate-destroyer-gui.exe",
        "bitrate-destroyer-web.exe"
    ) | ForEach-Object { Join-Path $outDir $_ } | Where-Object { Test-Path $_ }

    $sumFile = Join-Path $outDir "SHA256SUMS.txt"
    $lines = foreach ($b in $bins) {
        $hash = (Get-FileHash -Path $b -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $(Split-Path -Leaf $b)"
    }
    $lines | Set-Content -Path $sumFile -Encoding ASCII
    Write-Host "Release binaries & checksums written to $sumFile"
    Get-Content $sumFile
} finally {
    Pop-Location
}
