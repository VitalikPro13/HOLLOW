# Self-test of scripts/android_openssl_check.ps1 with made-up APKs:
#   pwsh scripts/android_openssl_check_selftest.ps1
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$check = Join-Path $PSScriptRoot 'android_openssl_check.ps1'
$dir = Join-Path ([IO.Path]::GetTempPath()) "openssl_check_$PID"
$failed = 0

function New-Repo([string]$version) {
    $repo = Join-Path $dir "repo_$version"
    $null = New-Item -ItemType Directory -Force (Join-Path $repo 'rust/hollow_core')
    [IO.File]::WriteAllText((Join-Path $repo 'rust/hollow_core/Cargo.lock'),
        "[[package]]`nname = `"openssl-src`"`nversion = `"400.0.3+$version`"`n`n[[package]]`nname = `"openssl-sys`"`nversion = `"0.9.119`"`n")
    return $repo
}

function New-Apk([string]$name, [hashtable]$files) {
    $path = Join-Path $dir "$name.apk"
    $zip = [IO.Compression.ZipFile]::Open($path, 'Create')
    try {
        foreach ($f in $files.Keys) {
            $s = $zip.CreateEntry($f).Open()
            $b = [Text.Encoding]::ASCII.GetBytes("ELF`0$($files[$f])`0end")
            $s.Write($b, 0, $b.Length); $s.Dispose()
        }
    } finally { $zip.Dispose() }
    return $path
}

# $want '' = accepted, else text the refusal must hold.
function Test-Case([string]$name, [string]$repo, [string]$apk, [string]$want) {
    $said = ''
    try { $null = & $check -Repo $repo -Apk $apk 6>&1 } catch { $said = "$_" }
    $ok = if ($want) { $said.Contains($want) } else { $said -eq '' }
    if ($ok) { Write-Host "ok    $name" } else { Write-Host "FAIL  $name (said: '$said')"; $script:failed++ }
}

$arm = 'lib/arm64-v8a/libhollow_core.so'; $v7 = 'lib/armeabi-v7a/libhollow_core.so'
$good = 'OpenSSL 4.0.4 1 Dec 2026'
try {
    $repo = New-Repo '4.0.4'
    $both = New-Apk 'both' @{ $arm = $good; $v7 = $good; 'lib/arm64-v8a/libflutter.so' = 'BoringSSL'; 'assets/x' = 'OpenSSL 1.1.1 1 Jan 2020' }
    Test-Case 'the pinned version in every ABI passes' $repo $both ''
    Test-Case 'a wrong pin is refused' (New-Repo '4.0.5') $both 'must carry OpenSSL 4.0.5 in every ABI: arm64-v8a carries OpenSSL 4.0.4; armeabi-v7a carries OpenSSL 4.0.4'
    Test-Case 'a pin that only starts the same is refused' (New-Repo '4.0.40') $both 'arm64-v8a carries OpenSSL 4.0.4'
    Test-Case 'one stale ABI is refused' $repo (New-Apk 'stale' @{ $arm = $good; $v7 = 'OpenSSL 3.5.8 1 Sep 2026' }) 'every ABI: armeabi-v7a carries OpenSSL 3.5.8.'
    Test-Case 'a second OpenSSL beside the pinned one is refused' $repo (New-Apk 'two' @{ $arm = "$good`0OpenSSL 3.5.8 1 Sep 2026" }) 'arm64-v8a carries OpenSSL 3.5.8, 4.0.4'
    Test-Case 'a newer one beside it is refused too' $repo (New-Apk 'newer' @{ $arm = "$good`0OpenSSL 4.1.0 1 Nov 2026" }) 'arm64-v8a carries OpenSSL 4.0.4, 4.1.0'
    Test-Case 'a core without OpenSSL is refused' $repo (New-Apk 'none' @{ $arm = 'undefined EVP_CipherInit_ex' }) 'arm64-v8a carries no OpenSSL'
    Test-Case 'an ABI without the core is refused' $repo (New-Apk 'nocore' @{ $arm = $good; 'lib/x86/libflutter.so' = 'x' }) 'x86 has no libhollow_core.so'
    Test-Case 'an APK without native code is refused' $repo (New-Apk 'empty' @{ 'classes.dex' = 'x' }) 'holds no native library'
    $bad = New-Repo '4.0.6'; [IO.File]::WriteAllText((Join-Path $bad 'rust/hollow_core/Cargo.lock'), '')
    Test-Case 'a lockfile without the pin is refused' $bad $both 'names openssl-src 0 times'
} finally { Remove-Item $dir -Recurse -Force -ErrorAction SilentlyContinue }
if ($failed) { throw "$failed case(s) failed" }
Write-Host 'android_openssl_check self-test: all passed'
