<#
.SYNOPSIS
    Hollow's Windows + Android release build: build, sign binaries, build and sign
    the installer, zip the portable folder, build (and with -SignAndroid sign) the APK.

.DESCRIPTION
    Everything lands in installer\Output\. macOS, iOS and Linux build on their own
    machines (build_macos_release.sh, build_ios.sh, build_linux_release.sh); this
    script never touches them.

    Steps (each can be skipped via switches):
      1. flutter build windows --release
      2. scripts\sign_release.ps1   (sign all .exe/.dll in the Release folder)
      3. Inno Setup compile installer\hollow.iss into setup.exe
      4. scripts\sign_file.ps1      (sign the setup.exe)
      5. Compress the Release folder into hollow-<ver>-win64.zip (portable)
      6. flutter build apk --release (unsigned). With only the old pin in the
         committed android\signing_pins.txt, android_signing.ps1 signs it with the
         old key and verifies it -> installer\Output\hollow-<tag>-android.apk.
         Once a release key is pinned it leaves hollow-<tag>-android-unsigned.apk:
         Vitalik signs it in his own terminal with scripts\android_sign_release.ps1
         (the release keystore password is never typed into this script).

    You will be prompted for the card PIN (typically once, cached for the session).

    No secrets in this script (key stays on card, PIN typed live, thumbprint
    public, paths come from the gitignored scripts\release.local.env),
    so it is safe to commit.

.PARAMETER Version
    Version string for output filenames + installer. Defaults to the version in pubspec.yaml.
    A quick patch (APP_BUILD N > 0 in rust/hollow_core/src/api/updater.rs) names every
    output hollow-<Version>-bN-*, so it never overwrites the release's files in
    installer\Output and release_provenance.py --build N finds it there.

.PARAMETER SkipWindows
    Skip every Windows step (1-5): build only the APK.

.PARAMETER SkipBuild
    Skip 'flutter build windows' (use the existing Release folder as-is).

.PARAMETER SkipSign
    Skip every signing step (an unsigned candidate build for testing; never a release).
    The APK is then left unsigned as hollow-<ver>-android-unsigned.apk.

.PARAMETER SignAndroid
    Sign the APK at the end of step 6 with scripts\android_sign_release.ps1, which asks
    for the release keystore password in this window. Only for Vitalik's own terminal:
    a run without a console (an agent's, a scheduled task's) stops before building.

.PARAMETER SkipInstaller
    Skip Inno Setup + installer signing (produce only the signed ZIP).

.PARAMETER SkipZip
    Skip the portable ZIP (produce only the installer).

.PARAMETER SkipAndroid
    Skip the Android APK build. Needed on a host without a full Unix perl and
    make, which OpenSSL's build asks for: a plain Windows PC, with Git's perl or without.

.EXAMPLE
    .\scripts\build_release.ps1 -SkipAndroid          # Windows only (the Mac builds the APK)
    .\scripts\build_release.ps1 -SignAndroid          # Windows + signed APK (your own terminal)
    .\scripts\build_release.ps1                       # Windows + unsigned APK
    .\scripts\build_release.ps1 -SkipWindows -SignAndroid  # the APK only
    .\scripts\build_release.ps1 -Version 0.5.1
#>

# Strict: an old flag (-OnlyPull, -SkipMacPull) fails instead of being ignored.
[CmdletBinding()]
param(
    [string]$Version,
    [switch]$SkipWindows,
    [switch]$SkipBuild,
    [switch]$SkipSign,
    [switch]$SignAndroid,
    [switch]$SkipInstaller,
    [switch]$SkipZip,
    [switch]$SkipAndroid
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
$releaseDir = Join-Path $repo 'build\windows\x64\runner\Release'
$outDir = Join-Path $repo 'installer\Output'

if ($SkipWindows) { $SkipBuild = $true; $SkipInstaller = $true; $SkipZip = $true }
if ($SkipWindows -and $SkipAndroid) { throw '-SkipWindows and -SkipAndroid leave nothing to build.' }

# Checked before any build: the password prompt comes after about 25 minutes of work.
if ($SignAndroid) {
    if ($SkipSign) { throw '-SignAndroid and -SkipSign contradict each other.' }
    if ($SkipAndroid) { throw '-SignAndroid needs the Android step; drop -SkipAndroid.' }
    if ([Console]::IsInputRedirected -or -not [Environment]::UserInteractive) {
        throw '-SignAndroid asks for the Android release keystore password: run it in your own terminal.'
    }
}

# The APK compiles OpenSSL (openssl-src), whose Configure refuses a perl with Windows paths.
# Git's perl has Unix paths but cannot print into a string (it warns and carries on), so
# OpenSSL's generated C comes out empty: that perl prints nothing here and is refused too.
# Without this the run would stop in step 6, after the Windows half was built and signed.
if (-not $SkipAndroid) {
    $perlDir = if (Get-Command perl -ErrorAction SilentlyContinue) { "$(& perl -MFile::Spec::Functions=rel2abs -e 'my $s; { open(local *STDOUT, q(>), \$s); print 1; } print rel2abs(chr(46)) if $s')" } else { '' }
    if ($perlDir -notmatch '/' -or -not (Get-Command make -ErrorAction SilentlyContinue)) {
        throw 'The APK cannot be built here: OpenSSL needs a full Unix perl (the one Git brings is cut down) and make. Build it on the Mac (scripts/build_android_release.sh) and pass -SkipAndroid here.'
    }
}

function Step($n, $msg) { Write-Host "`n==== [$n] $msg ====" -ForegroundColor Cyan }

# tray_manager's native core reads these from the build environment and would switch
# its menus to WinUI 3 and bundle the Windows App SDK bootstrap DLL.
foreach ($nativeVar in 'NATIVEAPI_ENABLE_WINUI3', 'NATIVEAPI_WINAPPSDK_DIR', 'NATIVEAPI_CPPWINRT_EXE', 'NATIVEAPI_WEBVIEW2_DIR') {
    if ([Environment]::GetEnvironmentVariable($nativeVar)) {
        throw "$nativeVar is set in this environment; a release build must not see it. Unset it and run again."
    }
}

# --- Load machine config (scripts\release.local.env) ---
function Read-EnvFile($path) {
    $h = @{}
    if (Test-Path $path) {
        foreach ($l in Get-Content $path) {
            $t = $l.Trim()
            if ($t -and -not $t.StartsWith('#') -and $t.Contains('=')) {
                $k, $v = $t.Split('=', 2)
                $h[$k.Trim()] = $v.Trim()
            }
        }
    }
    return $h
}
$cfg = Read-EnvFile (Join-Path $PSScriptRoot 'release.local.env')

# --- Resolve version from pubspec if not given ---
if (-not $Version) {
    $line = Get-Content (Join-Path $repo 'pubspec.yaml') | Where-Object { $_ -match '^version:' } | Select-Object -First 1
    if ($line -match '^version:\s*([0-9]+\.[0-9]+\.[0-9]+)') { $Version = $Matches[1] }
    else { throw 'Could not parse version from pubspec.yaml; pass -Version explicitly.' }
}
$updaterRs = Get-Content (Join-Path $repo 'rust\hollow_core\src\api\updater.rs') -Raw
$buildMatch = [regex]::Match($updaterRs, 'pub\(crate\) const APP_BUILD: u32 = ([0-9]+);')
if (-not $buildMatch.Success) { throw 'Could not read APP_BUILD from updater.rs.' }
$AppBuild = [int]$buildMatch.Groups[1].Value
$Tag = if ($AppBuild -gt 0) { "$Version-b$AppBuild" } else { $Version }
Write-Host "Hollow release pipeline - version $Version$(if ($AppBuild -gt 0) { " quick patch $AppBuild (files hollow-$Tag-*)" })" -ForegroundColor Green

# Release builds never use the shared debug Rust build (cargokit ignores it too).
Remove-Item Env:HOLLOW_CARGOKIT_SHARED_DIR -ErrorAction SilentlyContinue
# The Android release key's password belongs to android_sign_release.ps1 alone: from here
# it would reach every child (flutter, the Gradle daemon that outlives the run, cargo,
# Inno, signtool, scp).
Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue

# --- 1. Build ---
if (-not $SkipBuild) {
    Step 1 'flutter build windows --release'
    Push-Location $repo
    try {
        # The share audio capturer is built from the repo, not by flutter build,
        # which only copies whatever build it finds (#185).
        & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'build_screen_audio.ps1')
        if ($LASTEXITCODE -ne 0) { throw "screen audio capturer build failed with exit code $LASTEXITCODE" }
        # flutter_win.ps1 swaps Strawberry Perl's cmake for Visual Studio's, which
        # webcrypto's Windows build hook needs. Its own process keeps that PATH
        # away from step 6: the Android hook needs Strawberry's ninja.
        & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'flutter_win.ps1') build windows --release
        if ($LASTEXITCODE -ne 0) { throw "flutter build failed with exit code $LASTEXITCODE" }
    } finally { Pop-Location }
} else { Step 1 'flutter build (SKIPPED)' }

if (-not $SkipWindows) {
    if (-not (Test-Path $releaseDir)) { throw "Release folder not found: $releaseDir" }

    # Profile data or a portable marker in the Release folder ships to every user and
    # moves their copy onto it (#155). Checked before anything is signed or packed.
    . (Join-Path $PSScriptRoot 'release_payload_guard.ps1')
    Assert-ReleasePayloadClean $releaseDir
    # The ffmpeg and libcrypto that get signed and packed are the pinned ones.
    . (Join-Path $PSScriptRoot 'release_pins_guard.ps1')
    Assert-ReleasePins $releaseDir $repo
    Assert-CapturerCurrent $releaseDir $repo
}

# --- 2. Sign payload binaries ---
if ($SkipWindows) { Step 2 'Sign Release binaries (SKIPPED)' }
elseif (-not $SkipSign) {
    Step 2 'Sign Release binaries'
    & (Join-Path $PSScriptRoot 'sign_release.ps1') -Path $releaseDir
} else { Step 2 'Sign Release binaries (SKIPPED: unsigned candidate, never a release)' }

# --- 3 + 4. Installer ---
$setupExe = $null
if (-not $SkipInstaller) {
    Step 3 'Build installer (Inno Setup)'
    $isccCandidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    )
    $iscc = $isccCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $iscc) {
        $cmd = Get-Command ISCC.exe -ErrorAction SilentlyContinue
        if ($cmd) { $iscc = $cmd.Source }
    }
    if (-not $iscc) { throw 'Inno Setup compiler (ISCC.exe) not found. Install Inno Setup 6.' }

    $iss = Join-Path $repo 'installer\hollow.iss'
    & $iscc "/DAppVersion=$Version" "/Fhollow-$Tag-win64-setup" $iss
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup compile failed with exit code $LASTEXITCODE" }

    $setupExe = Join-Path $repo "installer\Output\hollow-$Tag-win64-setup.exe"
    if (-not (Test-Path $setupExe)) { throw "Expected installer not produced: $setupExe" }

    if (-not $SkipSign) {
        Step 4 'Sign installer'
        & (Join-Path $PSScriptRoot 'sign_file.ps1') -File $setupExe
    } else { Step 4 'Sign installer (SKIPPED)' }
} else { Step '3-4' 'Installer (SKIPPED)' }

# --- 5. Portable ZIP ---
$zipPath = $null
New-Item -ItemType Directory -Force -Path $outDir | Out-Null
if (-not $SkipZip) {
    Step 5 'Zip portable Release folder'
    $zipPath = Join-Path $outDir "hollow-$Tag-win64.zip"
    if (Test-Path $zipPath) { Remove-Item $zipPath -Force }
    # Exclude build/link artifacts and local logs so the portable ZIP matches the installer payload.
    $excludeExt = '.lib', '.exp', '.pdb', '.log'
    # NEVER use Compress-Archive here: it writes backslash entry names and
    # trailing-'\' directory entries (a ZIP spec violation) that the in-app
    # updater shipped in <= 0.9.4 fails to extract (issue #52, os error
    # 267/123). .NET ZipArchive with '/' separators extracts on EVERY updater
    # version, old and new.
    Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::Open($zipPath, 'Create')
    try {
        $rootLen = $releaseDir.TrimEnd('\').Length + 1
        Get-ChildItem $releaseDir -Recurse -File -Force |
            Where-Object { $excludeExt -notcontains $_.Extension } |
            ForEach-Object {
                $entryName = $_.FullName.Substring($rootLen) -replace '\\', '/'
                [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
                    $zip, $_.FullName, $entryName,
                    [System.IO.Compression.CompressionLevel]::Optimal)
            }
        # Keep empty dirs (e.g. data/flutter_assets/packages/) as explicit
        # '/'-terminated entries, matching what the installer lays down.
        Get-ChildItem $releaseDir -Recurse -Directory -Force | ForEach-Object {
            $hasFiles = Get-ChildItem $_.FullName -Recurse -File -Force |
                Where-Object { $excludeExt -notcontains $_.Extension } |
                Select-Object -First 1
            if (-not $hasFiles) {
                $entryName = ($_.FullName.Substring($rootLen) -replace '\\', '/') + '/'
                [void]$zip.CreateEntry($entryName)
            }
        }
    } finally { $zip.Dispose() }

    # True portable variant: same payload + the portable.txt marker, so identity,
    # DB and downloads live in hollow_data\ next to the exe (USB-stick install).
    # Kept as a SEPARATE artifact — adding the marker to the plain zip would
    # silently detach existing zip users from their %APPDATA% profile.
    $portableZipPath = Join-Path $outDir "hollow-$Tag-win64-portable.zip"
    if (Test-Path $portableZipPath) { Remove-Item $portableZipPath -Force }
    $markerPath = Join-Path $env:TEMP 'portable.txt'
    @(
        'Hollow portable mode marker.',
        'While this file sits next to hollow.exe, all data (identity key,',
        'encrypted database, downloaded files) lives in hollow_data\ in this',
        'folder instead of %APPDATA%. Delete this file (and hollow_data\) to',
        'switch back to a normal per-user install.'
    ) | Out-File -FilePath $markerPath -Encoding utf8
    Copy-Item $zipPath $portableZipPath -Force
    $zip = [System.IO.Compression.ZipFile]::Open($portableZipPath, 'Update')
    try {
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip, $markerPath, 'portable.txt',
            [System.IO.Compression.CompressionLevel]::Optimal)
    } finally { $zip.Dispose() }
    Remove-Item $markerPath -Force
} else { Step 5 'Zip (SKIPPED)' }

# --- 6. Android APK ---
$apkPath = $null
if (-not $SkipAndroid) {
    Step 6 'flutter build apk --release'
    # Before the build: a failed or interrupted run never leaves an earlier APK under this
    # release's name, and an edited pin file stops the run before 20 minutes of Gradle.
    . (Join-Path $PSScriptRoot 'android_signing.ps1')
    $null = Remove-AndroidReleaseOutputs $outDir $Tag
    $androidPins = Read-CommittedAndroidPins $repo
    Push-Location $repo
    try {
        # Run through cmd so the native tools' stderr merges into stdout: under
        # $ErrorActionPreference = 'Stop', PowerShell 5.1 turns a redirected
        # native stderr line (a CMake deprecation warning is enough) into a
        # terminating error. The log is kept because Gradle does NOT fail when
        # cargokit's Rust build fails: it packages whatever libhollow_core.so is
        # already in the output (2026-09-06, the 0.11 APK shipped 0.10.1's core
        # after a SQLCipher/OpenSSL compile error), so the log is scanned for it.
        $apkLog = Join-Path $env:TEMP 'hollow_build_apk.log'
        # AGP refuses to start when ANDROID_SDK_HOME sits beside ANDROID_USER_HOME
        # (it reads the former as the parent of .android, so the two disagree).
        if ($env:ANDROID_USER_HOME) { Remove-Item Env:ANDROID_SDK_HOME -ErrorAction SilentlyContinue }
        cmd /c "flutter build apk --release 2>&1" | Tee-Object -FilePath $apkLog
        if ($LASTEXITCODE -ne 0) { throw "flutter build apk failed with exit code $LASTEXITCODE" }
        $native = Select-String -Path $apkLog -Pattern '^SEVERE:|error occurred in cc-rs|warning: build failed' | Select-Object -First 3
        if ($native) {
            $native | ForEach-Object { Write-Host "  $($_.Line)" -ForegroundColor Red }
            throw "flutter build apk reported native (cargokit) build errors; the APK may carry a STALE libhollow_core.so. Full log: $apkLog"
        }
        # gradle.properties switches AGP's AAR compileSdk checks off for one known library;
        # with them back on, anything else they would catch stops the release.
        & pwsh -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'android_compile_sdk_check.ps1') -Repo $repo
        if ($LASTEXITCODE -ne 0) { throw 'the AAR compileSdk check failed (android_compile_sdk_check.ps1 output above)' }
        & (Join-Path $PSScriptRoot 'android_openssl_check.ps1') -Repo $repo -Apk (Join-Path $repo 'build\app\outputs\flutter-apk\app-release.apk')
    } finally { Pop-Location }
    # Gradle leaves the release APK unsigned; the committed pins decide what happens to it.
    $android = Invoke-AndroidReleaseStep -Repo $repo -OutDir $outDir -Tag $Tag `
        -BuiltApk (Join-Path $repo 'build\app\outputs\flutter-apk\app-release.apk') `
        -Pins $androidPins -Config $cfg -SkipSign:$SkipSign
    $apkPath = $android.Apk
    switch ($android.Mode) {
        'awaiting-release-key' {
            Write-Host "  APK built UNSIGNED: $apkPath" -ForegroundColor Yellow
            if ($SignAndroid) {
                # The signing script asks for the password itself, so it never reaches this
                # process's environment or its children; a refusal stops the run here.
                & (Join-Path $PSScriptRoot 'android_sign_release.ps1') $apkPath -Repo $repo
                $apkPath = Join-Path $outDir "hollow-$Tag-android.apk"
            } else {
                Write-Host "  Vitalik signs it in his own terminal (it asks for the release keystore password):" -ForegroundColor Yellow
                Write-Host "    .\scripts\android_sign_release.ps1 $apkPath" -ForegroundColor Yellow
            }
        }
        'unsigned' { Write-Host "  APK left unsigned (-SkipSign): $apkPath" -ForegroundColor Yellow }
        default { Write-Host "  APK signed and verified ($($android.Mode))" -ForegroundColor Green }
    }
} else { Step 6 'Android (SKIPPED)' }

# --- Summary ---
Write-Host "`n==== DONE - version $Version (files hollow-$Tag-*) ====" -ForegroundColor Green
if ($setupExe) { Write-Host "  Installer: $setupExe" -ForegroundColor Green }
if ($zipPath)  { Write-Host "  Portable:  $zipPath"  -ForegroundColor Green }
if ($apkPath)  { Write-Host "  Android:   $apkPath"  -ForegroundColor Green }
Write-Host "`n  installer\Output\ now holds:" -ForegroundColor Green
Get-ChildItem $outDir -File | Where-Object { $_.Name -like "*$Tag*" } |
    Sort-Object Name | ForEach-Object {
        Write-Host ("    {0,-42} {1,8:N1} MB" -f $_.Name, ($_.Length / 1MB)) -ForegroundColor Gray
    }
