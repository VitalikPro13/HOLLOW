<#
.SYNOPSIS
    Proves android.experimental.disableCompileSdkChecks hides only what it was added for.

.DESCRIPTION
    android/gradle.properties turns AGP 9's AAR compileSdk checks off for EVERY dependency,
    because androidx.core:core-telecom 1.1.0 asks for compileSdk 36.1 and compileSdk 37 breaks
    the cargokit copies in super_native_extensions and irondash_engine_context. The flag would
    also hide a later dependency that needs compileSdk 37 or 38, so this runs
    :app:checkReleaseAarMetadata with the flag OFF and passes only when every complaint is one
    of $Allowed. Any other complaint, or a Gradle failure that is not that check, fails.
    build_release.ps1 runs it after the APK build; wiki rules_platforms "Android build".

    Needs what `flutter build apk` leaves behind (android/gradlew, android/local.properties);
    on a fresh tree run `flutter build apk --config-only` first.

.PARAMETER Repo
    The repository root (default: the parent of this script's folder).

.PARAMETER LogFile
    Judge a saved Gradle log instead of running Gradle (self-test).
#>
param(
    [string]$Repo = (Split-Path -Parent $PSScriptRoot),
    [string]$LogFile
)
$ErrorActionPreference = 'Stop'

# Each entry is one AAR metadata issue as AGP words it, whitespace collapsed. Adding one needs
# the same look the first got: what the library needs from the newer SDK and why 36 is enough.
$Allowed = @(
    "Dependency 'androidx.core:core-telecom:1.1.0' requires libraries and applications that depend on it to compile against version 36.1 or later of the Android APIs."
)

function Test-AarMetadataLog([string]$text, [int]$exitCode) {
    if ($exitCode -eq 0) {
        Write-Host 'AAR metadata check passes with compileSdk checks ON: the flag hides nothing and can go.' -ForegroundColor Green
        return $true
    }
    $flat = ($text -replace '\s+', ' ')
    if ($flat -notmatch "Execution failed for task ':app:checkReleaseAarMetadata'") {
        Write-Host 'Gradle failed before or outside the AAR metadata check.' -ForegroundColor Red
        return $false
    }
    $count = 0
    if ($flat -match 'An issue was found when checking AAR metadata') { $count = 1 }
    elseif ($flat -match '(\d+) issues were found when checking AAR metadata') { $count = [int]$Matches[1] }
    if ($count -lt 1) {
        Write-Host 'The AAR metadata check failed without its issue list.' -ForegroundColor Red
        return $false
    }
    $known = @($Allowed | Where-Object { $flat.Contains($_) })
    $named = @([regex]::Matches($flat, "Dependency '[^']+'") | ForEach-Object { $_.Value })
    $unknown = @($named | Where-Object { $n = $_; -not ($known | Where-Object { $_.StartsWith($n + ' ') }) })
    if ($known.Count -ne $count -or $unknown.Count -gt 0) {
        Write-Host "The compileSdk flag hides $count issue(s); only $($known.Count) are known:" -ForegroundColor Red
        $unknown | Select-Object -Unique | ForEach-Object { Write-Host "  new: $_" -ForegroundColor Red }
        return $false
    }
    Write-Host "AAR metadata check: the compileSdk flag hides only the known issue(s) ($count)." -ForegroundColor Green
    return $true
}

if ($LogFile) {
    $text = Get-Content -Raw $LogFile
    $ok = Test-AarMetadataLog $text 1
    if (-not $ok) { exit 1 }
    exit 0
}

$android = Join-Path $Repo 'android'
$onWindows = [System.IO.Path]::DirectorySeparatorChar -eq '\'
$gradlew = Join-Path $android $(if ($onWindows) { 'gradlew.bat' } else { 'gradlew' })
foreach ($need in $gradlew, (Join-Path $android 'local.properties')) {
    if (-not (Test-Path $need)) { throw "$need is missing; run 'flutter build apk --config-only' first." }
}

# No daemon: one left behind holds the caller's output handles open, and a redirected caller
# (build_release under a log, ssh) then never sees this script end.
$gradleArgs = ':app:checkReleaseAarMetadata -Pandroid.experimental.disableCompileSdkChecks=false --no-daemon --console=plain'
Push-Location $android
try {
    # cmd merges stderr on Windows: Windows PowerShell 5.1 turns a redirected native stderr
    # line into a terminating error under 'Stop'.
    $ErrorActionPreference = 'Continue'
    if (-not $env:JAVA_HOME) {
        # Gradle needs the JDK Flutter builds with (Android Studio's, or `flutter config
        # --jdk-dir`), which Flutter finds itself and never exports.
        $doctor = if ($onWindows) { cmd /c 'flutter doctor -v 2>&1' } else { & flutter doctor -v 2>&1 | ForEach-Object { "$_" } }
        $java = $doctor | Select-String -Pattern 'Java binary at: (.+)[\\/]bin[\\/]java(\.exe)?\s*$' | Select-Object -First 1
        if (-not $java) { throw 'JAVA_HOME is not set and flutter doctor -v names no Java binary.' }
        $env:JAVA_HOME = $java.Matches[0].Groups[1].Value.Trim()
        Write-Host "JAVA_HOME = $env:JAVA_HOME (from flutter doctor)"
    }
    if ($onWindows) { $out = cmd /c "`"$gradlew`" $gradleArgs 2>&1" }
    else { $out = & $gradlew $gradleArgs.Split(' ') 2>&1 | ForEach-Object { "$_" } }
    $code = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
} finally { Pop-Location }
$text = ($out -join "`n")
if (-not (Test-AarMetadataLog $text $code)) {
    Write-Host $text
    exit 1
}
exit 0
