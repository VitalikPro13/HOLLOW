# fetch_ffmpeg.ps1: download the minimal Hollow ffmpeg build for Windows.
#
# Source and SHA-256 come from the win-x64 line of third_party/ffmpeg/ffmpeg_pins.txt
# (our own build-ffmpeg.yml release). A download with any other digest is deleted and
# the script fails; there is no fallback source, since the binary decodes peer media.
#
# Output: vendor/ffmpeg/ffmpeg-win-x64.exe + VERSION.txt
#
# Usage, from the repo root in PowerShell:
#   .\scripts\fetch_ffmpeg.ps1          download (or keep a copy that already verifies)
#   .\scripts\fetch_ffmpeg.ps1 -Check   verify vendor/ffmpeg only, download nothing

param([switch]$Check)

$ErrorActionPreference = "Stop"

$RepoRoot = [System.IO.Path]::GetFullPath((Join-Path $PSScriptRoot ".."))
$PinsFile = Join-Path $RepoRoot "third_party\ffmpeg\ffmpeg_pins.txt"
$VendorDir = Join-Path $RepoRoot "vendor\ffmpeg"
$dstFfmpeg = Join-Path $VendorDir "ffmpeg-win-x64.exe"
$dstVersion = Join-Path $VendorDir "VERSION.txt"

$Sha256 = $null
$Url = $null
$found = 0
foreach ($line in Get-Content -LiteralPath $PinsFile) {
    $fields = $line.Trim() -split '\s+'
    if ($fields[0] -ne 'win-x64') { continue }
    $found++
    if ($fields.Count -eq 3 -and $fields[1] -cmatch '^[0-9a-f]{64}$' -and $fields[2].StartsWith('https://')) {
        $Sha256 = $fields[1]
        $Url = $fields[2]
    }
}
if ($found -ne 1 -or -not $Sha256) {
    throw "expected exactly one 'win-x64 <sha256> <https url>' line in $PinsFile"
}

function Get-Sha256([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

Write-Host "==> Hollow ffmpeg fetcher (Windows x64)"
Write-Host "    Pin: $Sha256"

if ($Check) {
    if (-not (Test-Path -LiteralPath $dstFfmpeg)) { throw "$dstFfmpeg is missing; run scripts\fetch_ffmpeg.ps1" }
    $got = Get-Sha256 $dstFfmpeg
    if ($got -ne $Sha256) {
        throw "$dstFfmpeg has sha256 $got, not the pinned $Sha256; delete it and run scripts\fetch_ffmpeg.ps1"
    }
    Write-Host "==> OK: vendor ffmpeg matches the pin"
    exit 0
}

if (-not (Test-Path $VendorDir)) {
    New-Item -ItemType Directory -Path $VendorDir -Force | Out-Null
}

if ((Test-Path -LiteralPath $dstFfmpeg) -and ((Get-Sha256 $dstFfmpeg) -eq $Sha256)) {
    Write-Host "    vendor copy already matches the pin, not downloading"
} else {
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13
    # Only a verified file ever takes the name CMake bundles.
    $part = "$dstFfmpeg.part"
    Remove-Item -LiteralPath $part -Force -ErrorAction SilentlyContinue
    Write-Host "==> Downloading $Url"
    Invoke-WebRequest -Uri $Url -OutFile $part -UseBasicParsing
    $got = Get-Sha256 $part
    if ($got -ne $Sha256) {
        Remove-Item -LiteralPath $part -Force
        throw "downloaded ffmpeg has sha256 $got, not the pinned $Sha256; refusing it"
    }
    Move-Item -LiteralPath $part -Destination $dstFfmpeg -Force
    Write-Host "    sha256 verified"
}

# --- Smoke test ---
$ffmpegSize = (Get-Item $dstFfmpeg).Length
Write-Host ""
Write-Host "==> Verifying ffmpeg binary..."
try {
    $versionOutput = & $dstFfmpeg -hide_banner -version 2>&1 | Select-Object -First 1
    Write-Host "    $versionOutput"
} catch {
    Write-Error "ffmpeg binary failed to execute: $_"
    exit 1
}

$encoders = & $dstFfmpeg -hide_banner -encoders 2>&1 | Out-String
$hasOpus = $encoders -match "libopus"
$hasWebp = $encoders -match "libwebp"
if (-not $hasOpus) { Write-Warning "libopus encoder not found" }
if (-not $hasWebp) { Write-Warning "libwebp encoder not found" }
if ($hasOpus -and $hasWebp) { Write-Host "    libopus + libwebp: OK" }

# --- Write VERSION.txt ---
$versionInfo = @"
Source: $Url
SHA-256: $Sha256
Version: $versionOutput
Fetched: $(Get-Date -Format "yyyy-MM-dd HH:mm:ss")
License: LGPL 2.1 or later (run as a separate process, not linked)
Size: $([math]::Round($ffmpegSize / 1MB, 1)) MB
"@
Set-Content -LiteralPath $dstVersion -Value $versionInfo -Encoding utf8
Write-Host "    Wrote -> $dstVersion"

Write-Host ""
Write-Host "==> Done. ffmpeg ready at:"
Write-Host "    $dstFfmpeg"
Write-Host "    Size: $([math]::Round($ffmpegSize / 1MB, 1)) MB"
