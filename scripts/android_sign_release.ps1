<#
.SYNOPSIS
    Signs a release APK with the Android release key (APK v3 rotation). Vitalik runs it
    in his OWN terminal, after build_release.ps1 step 6 left the unsigned APK.

.DESCRIPTION
    Once android/signing_pins.txt pins a release key, build_release.ps1 (which the
    release agent runs in the background) builds the APK but cannot sign it: the release
    keystore's password is typed here and nowhere else, so it never reaches an agent's
    transcript or a build tool's environment. This script reads the pins as committed at
    HEAD, asks for the password, signs through scripts/android_signing.ps1 (v3 only, by the
    release key, carrying the lineage from the old key), checks the certificate, the
    lineage, minSdk 28 and the 16 KB alignment, and writes hollow-<tag>-android.apk next to
    the input. The unsigned input is deleted once the signed APK is in place.

    Paths come from scripts\release.local.env: ANDROID_RELEASE_KEYSTORE,
    ANDROID_RELEASE_KEY_ALIAS, ANDROID_LINEAGE. The old key is not used here.

.PARAMETER Apk
    The unsigned APK step 6 left: installer\Output\hollow-<tag>-android-unsigned.apk.

.PARAMETER Repo
    The checkout whose committed pins decide (default: this script's own checkout).

.EXAMPLE
    .\scripts\android_sign_release.ps1 installer\Output\hollow-0.16.0-android-unsigned.apk
#>
param(
    [Parameter(Mandatory, Position = 0)][string]$Apk,
    [string]$Repo
)

$ErrorActionPreference = 'Stop'
# Only the typed password counts; one inherited from the environment is dropped unread.
Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue
. (Join-Path $PSScriptRoot 'android_signing.ps1')
if (-not $Repo) { $Repo = Split-Path $PSScriptRoot -Parent }

$leaf = Split-Path $Apk -Leaf
if ($leaf -notmatch '^(hollow-.+-android)-unsigned\.apk$') {
    throw "expected the unsigned APK build_release.ps1 leaves (hollow-<tag>-android-unsigned.apk), got $leaf"
}
$outApk = Join-Path (Split-Path $Apk -Parent) "$($Matches[1]).apk"
# An earlier run's APK never survives under this release's name, whatever happens next.
foreach ($f in @($outApk, "$outApk.partial")) {
    if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
}

$pins = Read-CommittedAndroidPins $Repo
if (-not $pins.New) {
    throw "no 'new' pin is committed: build_release.ps1 signs with the old key itself, nothing to do here"
}
if ([Console]::IsInputRedirected -or -not [Environment]::UserInteractive) {
    throw 'run this in your own terminal: it asks for the Android release keystore password'
}
if (-not (Test-Path -LiteralPath $Apk)) { throw "missing: $Apk" }

$cfg = @{}
$envFile = Join-Path $PSScriptRoot 'release.local.env'
if (Test-Path -LiteralPath $envFile) {
    foreach ($l in Get-Content -LiteralPath $envFile) {
        $t = $l.Trim()
        if ($t -and -not $t.StartsWith('#') -and $t.Contains('=')) {
            $k, $v = $t.Split('=', 2)
            $cfg[$k.Trim()] = $v.Trim()
        }
    }
}

$releaseKs = $cfg['ANDROID_RELEASE_KEYSTORE']
$password = Read-Host -AsSecureString "Password of the Android release keystore $releaseKs"
$mode = Invoke-AndroidReleaseSign -Repo $Repo -InApk $Apk -OutApk $outApk -Pins $pins `
    -ReleaseKeystore $releaseKs -ReleaseKeyAlias $cfg['ANDROID_RELEASE_KEY_ALIAS'] `
    -Lineage $cfg['ANDROID_LINEAGE'] -ReleaseKsPassword $password
Remove-Item -LiteralPath $Apk -Force
Write-Host "APK signed and verified ($mode): $outApk" -ForegroundColor Green
