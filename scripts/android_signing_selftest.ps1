# Self-test for android_signing.ps1 with THROWAWAY keys made here (never the real ones):
# a tiny APK is linked with aapt2, signed both ways, and every wrong key, scheme, lineage
# or configuration is refused. Needs the Android SDK (build-tools 33+, one platform) and
# a JDK (JAVA_HOME or Android Studio's jbr).
#   pwsh scripts/android_signing_selftest.ps1                 # macOS, Linux
#   powershell -File scripts\android_signing_selftest.ps1     # Windows
# Windows PowerShell 5.1: no pwsh-only syntax.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'android_signing.ps1')
$repo = Split-Path $PSScriptRoot -Parent

$script:Passed = 0
$script:Failed = @()
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:Passed++; Write-Host "PASS $name" -ForegroundColor Green }
    else { $script:Failed += $name; Write-Host "FAIL $name $detail" -ForegroundColor Red }
}
# The refusal message, or '' when the block passed.
function Refusal([scriptblock]$Block) {
    try { $null = & $Block; return '' } catch { return "$($_.Exception.Message)" }
}

$bt = Initialize-AndroidSigningTools $repo
$exe = if (Test-WindowsHost) { '.exe' } else { '' }
$keytool = Join-Path $script:AndroidJavaHome "bin/keytool$exe"
$aapt2 = Join-Path $bt "aapt2$exe"
$sdk = Get-AndroidSdkDir $repo
$platform = @(Get-ChildItem -LiteralPath (Join-Path $sdk 'platforms') -Directory |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'android.jar') } | Sort-Object Name -Descending)[0]
if (-not $platform) { throw "no platforms/*/android.jar under $sdk" }

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("hollow-android-signing-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tmp | Out-Null
$savedPass = $env:HOLLOW_ANDROID_RELEASE_KS_PASS
try {
    function T([string]$name) { return (Join-Path $tmp $name) }

    function New-Key([string]$file, [string]$alias, [string]$dn, [int]$bits) {
        $r = Invoke-AndroidTool $keytool @('-genkeypair', '-keystore', (T $file), '-storetype', 'PKCS12',
            '-storepass', 'android', '-alias', $alias, '-keyalg', 'RSA', '-keysize', "$bits",
            '-validity', '10000', '-dname', $dn)
        if ($r.Code -ne 0) { throw "keytool failed: $($r.Lines -join ' ')" }
    }
    New-Key 'old.p12' 'androiddebugkey' 'CN=Android Debug,O=Android,C=US' 2048
    New-Key 'new.p12' 'release' 'CN=Selftest release,O=TEST,C=US' 4096
    New-Key 'stranger.p12' 'androiddebugkey' 'CN=Android Debug,O=Android,C=US' 2048
    $env:HOLLOW_ANDROID_RELEASE_KS_PASS = 'android'

    function Get-Cert([string]$ks, [string]$alias) {
        $r = Invoke-AndroidTool $keytool @('-list', '-v', '-keystore', (T $ks), '-storepass', 'android', '-alias', $alias)
        foreach ($l in $r.Lines) { if ($l -match 'SHA256:\s*([0-9A-F:]{95})') { return $Matches[1].Replace(':', '').ToLower() } }
        throw "no SHA256 for $ks"
    }
    $oldCert = Get-Cert 'old.p12' 'androiddebugkey'
    $newCert = Get-Cert 'new.p12' 'release'
    $strangerCert = Get-Cert 'stranger.p12' 'androiddebugkey'

    function New-Pins([string]$file, [string]$old, [string]$new) {
        $lines = @('# selftest', "old $old")
        if ($new) { $lines += "new $new" }
        [System.IO.File]::WriteAllLines((T $file), [string[]]$lines)
        return (T $file)
    }
    $legacyPins = New-Pins 'legacy.txt' $oldCert ''
    $rotPins = New-Pins 'rot.txt' $oldCert $newCert
    $wrongNewPins = New-Pins 'wrongnew.txt' $oldCert $strangerCert

    # Lineages: the right one, and two with the old signer's capabilities wrong.
    function New-Lineage([string]$file, [string[]]$oldCaps, [string]$oldKs = 'old.p12', [string]$newKs = 'new.p12', [string]$newAlias = 'release', [string]$oldAlias = 'androiddebugkey') {
        $a = @('rotate', '--out', (T $file), '--old-signer', '--ks', (T $oldKs), '--ks-key-alias', $oldAlias, '--ks-pass', 'pass:android') + $oldCaps +
            @('--new-signer', '--ks', (T $newKs), '--ks-key-alias', $newAlias, '--ks-pass', 'pass:android')
        $r = Invoke-AndroidTool $script:ApkSigner $a
        if ($r.Code -ne 0) { throw "rotate failed: $($r.Lines -join ' ')" }
        return (T $file)
    }
    $lineage = New-Lineage 'good.lineage' @()
    $rollbackLineage = New-Lineage 'rollback.lineage' @('--set-rollback', 'true')
    $noDataLineage = New-Lineage 'nodata.lineage' @('--set-installed-data', 'false')
    $reversedLineage = New-Lineage 'reversed.lineage' @() 'new.p12' 'old.p12' 'androiddebugkey' 'release'

    # A minimal APK (minSdk 24 like the app), plain and debuggable.
    function New-Apk([string]$name, [bool]$debuggable) {
        $dir = T "src-$name"
        New-Item -ItemType Directory -Force $dir | Out-Null
        $dbg = if ($debuggable) { ' android:debuggable="true"' } else { '' }
        $manifest = '<?xml version="1.0" encoding="utf-8"?>' +
        '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.anonlisten.signingselftest" android:versionCode="1" android:versionName="1">' +
        '<uses-sdk android:minSdkVersion="24" android:targetSdkVersion="36"/>' +
        "<application android:hasCode=`"false`"$dbg/></manifest>"
        [System.IO.File]::WriteAllText((Join-Path $dir 'AndroidManifest.xml'), $manifest)
        $r = Invoke-AndroidTool $aapt2 @('link', '-o', (T $name), '--manifest', (Join-Path $dir 'AndroidManifest.xml'), '-I', (Join-Path $platform.FullName 'android.jar'))
        if ($r.Code -ne 0) { throw "aapt2 link failed: $($r.Lines -join ' ')" }
        return (T $name)
    }
    $unsigned = New-Apk 'unsigned.apk' $false
    $debugUnsigned = New-Apk 'debug-unsigned.apk' $true

    function Sign([string]$out, [string]$pins, [hashtable]$extra = @{}) {
        $p = @{ Repo = $repo; InApk = $unsigned; OutApk = (T $out); PinFile = $pins; OldKeystore = (T 'old.p12') }
        foreach ($k in $extra.Keys) { $p[$k] = $extra[$k] }
        return (Invoke-AndroidReleaseSign @p)
    }
    $rotArgs = @{ ReleaseKeystore = (T 'new.p12'); ReleaseKeyAlias = 'release'; Lineage = $lineage }

    # --- what passes ---
    $mode = ''
    $err = Refusal { $script:mode = Sign 'legacy.apk' $legacyPins }
    Check 'legacy pins sign v2 with the old key' ($err -eq '' -and $script:mode -eq 'legacy') $err
    $err = Refusal { $script:mode = Sign 'rotated.apk' $rotPins $rotArgs }
    Check 'rotation pins sign old v2 + new v3 with the lineage' ($err -eq '' -and $script:mode -eq 'rotation') $err
    $rot = Get-ApkSignatureReport (T 'rotated.apk')
    Check 'the rotated APK has v2 and v3, no v3.1' ($rot.Schemes['v2'] -and $rot.Schemes['v3'] -and -not $rot.Schemes['v3.1'])
    $r27 = Get-ApkSignatureReport (T 'rotated.apk') @('--max-sdk-version', '27')
    Check 'Android 7 to 8.1 see the old key' (@($r27.Certs).Count -eq 1 -and $r27.Certs[0] -eq $oldCert)

    # --- wrong keys ---
    $err = Refusal { Assert-AndroidApkSignature (T 'legacy.apk') (Read-AndroidSigningPins $rotPins) }
    Check 'rotation pins refuse an old-key-only APK' ($err -match 'no v3 signature') $err
    $err = Refusal { Assert-AndroidApkSignature (T 'rotated.apk') (Read-AndroidSigningPins $legacyPins) }
    Check 'legacy pins refuse a rotated APK' ($err -match 'carries a v3 signature') $err
    $err = Refusal { Assert-AndroidApkSignature (T 'rotated.apk') (Read-AndroidSigningPins $wrongNewPins) }
    Check 'a different release key is refused' ($err -match 'expected') $err
    $err = Refusal { Sign 'stranger.apk' $legacyPins @{ OldKeystore = (T 'stranger.p12') } }
    Check 'a regenerated debug key is refused' ($err -match 'Android 7 to 8.1' -and -not (Test-Path (T 'stranger.apk'))) $err
    $err = Refusal { Sign 'stranger-rot.apk' $rotPins @{ ReleaseKeystore = (T 'stranger.p12'); ReleaseKeyAlias = 'androiddebugkey'; Lineage = $lineage } }
    Check 'a release keystore outside the lineage is refused' ($err -ne '' -and -not (Test-Path (T 'stranger-rot.apk'))) $err

    # --- wrong schemes ---
    function Raw-Sign([string]$out, [string[]]$a) {
        $r = Invoke-AndroidTool $script:ApkSigner (@('sign', '--in', $unsigned, '--out', (T $out)) + $a)
        if ($r.Code -ne 0) { throw "raw sign failed: $($r.Lines -join ' ')" }
        return (T $out)
    }
    $oldKs = @('--ks', (T 'old.p12'), '--ks-pass', 'pass:android')
    $newKs = @('--next-signer', '--ks', (T 'new.p12'), '--ks-pass', 'pass:android')
    $v31 = Raw-Sign 'v31.apk' (@('--lineage', $lineage) + $oldKs + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $v31 (Read-AndroidSigningPins $rotPins) }
    Check 'rotation only for Android 13+ (v3.1) is refused' ($err -match 'v3\.1') $err
    $v3only = Raw-Sign 'v3only.apk' (@('--v2-signing-enabled', 'false', '--min-sdk-version', '28', '--rotation-min-sdk-version', '28', '--lineage', $lineage) + $oldKs + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $v3only (Read-AndroidSigningPins $rotPins) }
    Check 'an APK without v2 is refused' ($err -ne '') $err
    $twoV2 = Raw-Sign 'two-v2.apk' (@('--v1-signing-enabled', 'false', '--v3-signing-enabled', 'false') + $oldKs + @('--next-signer', '--ks', (T 'stranger.p12'), '--ks-pass', 'pass:android'))
    $err = Refusal { Assert-AndroidApkSignature $twoV2 (Read-AndroidSigningPins $legacyPins) }
    Check 'a second v2 signer beside the old key is refused' ($err -match 'signed by') $err
    $noLineage = Raw-Sign 'newonly.apk' @('--ks', (T 'new.p12'), '--ks-pass', 'pass:android')
    $err = Refusal { Assert-AndroidApkSignature $noLineage (Read-AndroidSigningPins $rotPins) }
    Check 'the new key alone (no lineage, v2 by new) is refused' ($err -ne '') $err

    # --- wrong lineages ---
    $err = Refusal { Sign 'rb.apk' $rotPins @{ ReleaseKeystore = (T 'new.p12'); ReleaseKeyAlias = 'release'; Lineage = $rollbackLineage } }
    Check 'a lineage giving the old key rollback is refused before signing' ($err -match 'rollback\.lineage lineage: .*rollback') $err
    $rbApk = Raw-Sign 'rb-raw.apk' (@('--rotation-min-sdk-version', '28', '--lineage', $rollbackLineage) + $oldKs + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $rbApk (Read-AndroidSigningPins $rotPins) }
    Check 'an APK whose lineage gives the old key rollback is refused' ($err -match 'rollback') $err
    $err = Refusal { Sign 'nd.apk' $rotPins @{ ReleaseKeystore = (T 'new.p12'); ReleaseKeyAlias = 'release'; Lineage = $noDataLineage } }
    Check 'a lineage without installed data is refused before signing' ($err -match 'nodata\.lineage lineage: .*installed-data') $err
    $err = Refusal { Assert-AndroidLineage (Get-AndroidLineage $reversedLineage) (Read-AndroidSigningPins $rotPins) 'reversed' }
    Check 'a reversed lineage is refused' ($err -match 'expected') $err

    # --- configuration ---
    $err = Refusal { Sign 'cfg1.apk' $rotPins }
    Check 'a new pin without the release key configured stops' ($err -match 'must all be configured') $err
    $err = Refusal { Sign 'cfg2.apk' $legacyPins $rotArgs }
    Check 'a release key without a new pin stops' ($err -match "no 'new' pin") $err
    $err = Refusal { Sign 'dbg.apk' $legacyPins @{ InApk = $debugUnsigned } }
    Check 'a debuggable APK is refused' ($err -match 'debuggable') $err
    $err = Refusal { $script:mode = Sign 'dbg-ok.apk' $legacyPins @{ InApk = $debugUnsigned; AllowDebuggable = $true } }
    Check 'a debuggable APK signs with -AllowDebuggable' ($err -eq '') $err
    $bad = T 'bad.txt'
    [System.IO.File]::WriteAllLines($bad, [string[]]@("old $oldCert", "old $newCert"))
    Check 'two old pins are refused' ((Refusal { Read-AndroidSigningPins $bad }) -match 'two')
    [System.IO.File]::WriteAllLines($bad, [string[]]@("new $newCert"))
    Check 'no old pin is refused' ((Refusal { Read-AndroidSigningPins $bad }) -match "no 'old'")
    [System.IO.File]::WriteAllLines($bad, [string[]]@("old $($oldCert.ToUpper())"))
    Check 'an unreadable pin is refused' ((Refusal { Read-AndroidSigningPins $bad }) -match 'unreadable')
    $real = Read-AndroidSigningPins (Join-Path $repo 'android/signing_pins.txt')
    Check 'the repo pin file reads' ($real.Old -eq 'b18fce373d9dabc8b8fbb08286baa87b262295be738471e22321854b1c5a2ff8')
} finally {
    $env:HOLLOW_ANDROID_RELEASE_KS_PASS = $savedPass
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
if ($script:Failed.Count -gt 0) {
    Write-Host "$($script:Passed) passed, $($script:Failed.Count) FAILED: $($script:Failed -join '; ')" -ForegroundColor Red
    exit 1
}
Write-Host "all $($script:Passed) checks passed" -ForegroundColor Green
