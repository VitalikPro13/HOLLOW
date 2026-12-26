<#
.SYNOPSIS
    Refuses an APK whose database code does not carry the OpenSSL the lockfile pins.

.DESCRIPTION
    Every ABI in the APK must hold a libhollow_core.so naming exactly one OpenSSL, the version
    rust/hollow_core/Cargo.lock pins through openssl-src. It reads the finished file, because a
    build can go wrong without an error: a library from before an OpenSSL bump that Gradle packages again, another
    libcrypto the linker found, or none at all (the linker leaves the symbols undefined and the
    app dies at start). build_release.ps1 and build_android_release.sh run it before the APK
    gets its release name; wiki rules_platforms "Android build".

.PARAMETER Apk
    The APK, signed or not.

.PARAMETER Repo
    The repository root (default: the parent of this script's folder).
#>
param(
    [Parameter(Mandatory = $true)][string]$Apk,
    [string]$Repo = (Split-Path -Parent $PSScriptRoot)
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem

$lock = [IO.File]::ReadAllText((Join-Path $Repo 'rust/hollow_core/Cargo.lock'))
$pins = [regex]::Matches($lock, 'name = "openssl-src"\r?\nversion = "[0-9.]+\+([0-9.]+)"')
if ($pins.Count -ne 1) { throw "Cargo.lock names openssl-src $($pins.Count) times, not once." }
$pin = $pins[0].Groups[1].Value

$latin1 = [Text.Encoding]::GetEncoding(28591)
$problems = @()
$zip = [IO.Compression.ZipFile]::OpenRead((Resolve-Path -LiteralPath $Apk).ProviderPath)
try {
    $abis = @($zip.Entries | ForEach-Object { if ($_.FullName -cmatch '^lib/([^/]+)/') { $Matches[1] } } | Sort-Object -Unique)
    if ($abis.Count -eq 0) { throw "$Apk holds no native library." }
    foreach ($abi in $abis) {
        $entry = $zip.GetEntry("lib/$abi/libhollow_core.so")
        if (-not $entry) { $problems += "$abi has no libhollow_core.so"; continue }
        $buffer = New-Object IO.MemoryStream
        $stream = $entry.Open()
        try { $stream.CopyTo($buffer) } finally { $stream.Dispose() }
        # The text OpenSSL_version() returns, which SQLCipher asks for: "OpenSSL 4.0.4 1 Dec 2026".
        $found = @([regex]::Matches($latin1.GetString($buffer.ToArray()), 'OpenSSL (\d+\.\d+\.\d+\S*) \d{1,2} [A-Z][a-z]{2} \d{4}') |
            ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique)
        if ($found.Count -ne 1 -or $found[0] -cne $pin) {
            $said = if ($found.Count) { "OpenSSL $($found -join ', ')" } else { 'no OpenSSL' }
            $problems += "$abi carries $said"
        }
    }
} finally { $zip.Dispose() }

if ($problems.Count) { throw "The APK must carry OpenSSL $pin in every ABI: $($problems -join '; ')." }
Write-Host "OpenSSL $pin is in every ABI of the APK ($($abis -join ', '))." -ForegroundColor Green
