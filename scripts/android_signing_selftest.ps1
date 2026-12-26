# Self-test for android_signing.ps1 and android_sign_release.ps1 with THROWAWAY keys made
# here (never the real ones): a tiny APK is linked with aapt2, signed both ways, and every
# wrong key, scheme, lineage, alignment, stale output or configuration is refused.
# scripts/fdroid/fetch_release_selftest.ps1 covers what an F-Droid APK needs on top. Needs
# the Android SDK (build-tools 35+, one platform), a JDK (JAVA_HOME or Android Studio's
# jbr) and git.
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
Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue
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
    $releasePass = ConvertTo-SecureString 'android' -AsPlainText -Force

    function Get-Cert([string]$ks, [string]$alias) {
        $r = Invoke-AndroidTool $keytool @('-list', '-v', '-keystore', (T $ks), '-storepass', 'android', '-alias', $alias)
        foreach ($l in $r.Lines) { if ($l -match 'SHA256:\s*([0-9A-F:]{95})') { return $Matches[1].Replace(':', '').ToLower() } }
        throw "no SHA256 for $ks"
    }
    $oldCert = Get-Cert 'old.p12' 'androiddebugkey'
    $newCert = Get-Cert 'new.p12' 'release'
    $strangerCert = Get-Cert 'stranger.p12' 'androiddebugkey'

    function New-PinLines([string]$old, [string]$new) {
        $lines = @('# selftest', "old $old")
        if ($new) { $lines += "new $new" }
        return [string[]]$lines
    }
    function New-Pins([string]$file, [string]$old, [string]$new) {
        [System.IO.File]::WriteAllLines((T $file), (New-PinLines $old $new))
        return (T $file)
    }
    $legacyPins = New-Pins 'legacy.txt' $oldCert ''
    $rotPins = New-Pins 'rot.txt' $oldCert $newCert
    $wrongNewPins = New-Pins 'wrongnew.txt' $oldCert $strangerCert

    # Lineages: the right one (the old signer keeps installed data and permission only), one
    # per old-signer capability set wrong, apksigner's defaults, and a reversed one.
    $goodCaps = [ordered]@{ '--set-installed-data' = 'true'; '--set-shared-uid' = 'false'; '--set-permission' = 'true'; '--set-rollback' = 'false'; '--set-auth' = 'false' }
    function Caps([string]$flip = '') {
        $a = @()
        foreach ($k in $goodCaps.Keys) {
            $v = $goodCaps[$k]
            if ($k -eq $flip) { if ($v -eq 'true') { $v = 'false' } else { $v = 'true' } }
            $a += @($k, $v)
        }
        return [string[]]$a
    }
    function New-Lineage([string]$file, [string[]]$oldCaps, [string]$oldKs = 'old.p12', [string]$newKs = 'new.p12', [string]$newAlias = 'release', [string]$oldAlias = 'androiddebugkey') {
        $a = @('rotate', '--out', (T $file), '--old-signer', '--ks', (T $oldKs), '--ks-key-alias', $oldAlias, '--ks-pass', 'pass:android') + $oldCaps +
            @('--new-signer', '--ks', (T $newKs), '--ks-key-alias', $newAlias, '--ks-pass', 'pass:android')
        $r = Invoke-AndroidTool $script:ApkSigner $a
        if ($r.Code -ne 0) { throw "rotate failed: $($r.Lines -join ' ')" }
        return (T $file)
    }
    $lineage = New-Lineage 'good.lineage' (Caps)
    $defaultLineage = New-Lineage 'default.lineage' @()
    $rollbackLineage = New-Lineage 'rollback.lineage' (Caps '--set-rollback')
    $noDataLineage = New-Lineage 'nodata.lineage' (Caps '--set-installed-data')
    $permLineage = New-Lineage 'perm.lineage' (Caps '--set-permission')
    $uidLineage = New-Lineage 'uid.lineage' (Caps '--set-shared-uid')
    $authLineage = New-Lineage 'auth.lineage' (Caps '--set-auth')
    $reversedLineage = New-Lineage 'reversed.lineage' (Caps) 'new.p12' 'old.p12' 'androiddebugkey' 'release'

    # A minimal APK (minSdk 24 like every APK to 0.15, or 28 like the app now): plain,
    # debuggable, or with a stored native library page-aligned to 4 KB or 16 KB.
    function New-Apk([string]$name, [bool]$debuggable, [string]$libPages = '', [int]$minSdk = 24, [int]$code = 1) {
        $dir = T "src-$name"
        New-Item -ItemType Directory -Force $dir | Out-Null
        $dbg = if ($debuggable) { ' android:debuggable="true"' } else { '' }
        $manifest = '<?xml version="1.0" encoding="utf-8"?>' +
        '<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="com.anonlisten.signingselftest" android:versionCode="' + $code + '" android:versionName="1">' +
        "<uses-sdk android:minSdkVersion=`"$minSdk`" android:targetSdkVersion=`"36`"/>" +
        "<application android:hasCode=`"false`"$dbg/></manifest>"
        [System.IO.File]::WriteAllText((Join-Path $dir 'AndroidManifest.xml'), $manifest)
        $linked = if ($libPages) { T "raw-$name" } else { T $name }
        $link = @('link', '-o', $linked, '--manifest', (Join-Path $dir 'AndroidManifest.xml'), '-I', (Join-Path $platform.FullName 'android.jar'))
        if ($libPages) {
            New-Item -ItemType Directory -Force (Join-Path $dir 'assets') | Out-Null
            [System.IO.File]::WriteAllBytes((Join-Path $dir 'assets/libprobe.so'), (New-Object byte[] 5000))
            $link += @('-A', (Join-Path $dir 'assets'), '-0', 'so')
        }
        $r = Invoke-AndroidTool $aapt2 $link
        if ($r.Code -ne 0) { throw "aapt2 link failed: $($r.Lines -join ' ')" }
        if ($libPages) {
            $pageArgs = if ($libPages -eq '4k') { @('-p') } else { @('-P', '16') }
            $r = Invoke-AndroidTool $script:ZipAlign (@('-f') + $pageArgs + @('4', $linked, (T $name)))
            if ($r.Code -ne 0) { throw "zipalign failed: $($r.Lines -join ' ')" }
        }
        return (T $name)
    }
    $unsigned = New-Apk 'unsigned.apk' $false
    $unsigned28 = New-Apk 'unsigned28.apk' $false '' 28
    $debugUnsigned = New-Apk 'debug-unsigned.apk' $true
    $lib4k = New-Apk 'lib4k.apk' $false '4k'
    $lib16k = New-Apk 'lib16k.apk' $false '16k'

    function Sign([string]$out, [string]$pins, [hashtable]$extra = @{}) {
        $p = @{ Repo = $repo; InApk = $unsigned; OutApk = (T $out); Pins = (Read-AndroidSigningPins $pins); OldKeystore = (T 'old.p12') }
        foreach ($k in $extra.Keys) { $p[$k] = $extra[$k] }
        return (Invoke-AndroidReleaseSign @p)
    }
    $rotArgs = @{ InApk = $unsigned28; ReleaseKeystore = (T 'new.p12'); ReleaseKeyAlias = 'release'; Lineage = $lineage; ReleaseKsPassword = $releasePass }
    function RotWith([hashtable]$over) {
        $h = @{}
        foreach ($k in $rotArgs.Keys) { $h[$k] = $rotArgs[$k] }
        foreach ($k in $over.Keys) { $h[$k] = $over[$k] }
        return $h
    }
    function Stale([string]$name) { [System.IO.File]::WriteAllText((T $name), 'STALE') }

    # --- what passes ---
    $mode = ''
    $err = Refusal { $script:mode = Sign 'legacy.apk' $legacyPins }
    Check 'legacy pins sign v2 with the old key' ($err -eq '' -and $script:mode -eq 'legacy') $err
    $err = Refusal { $script:mode = Sign 'legacy28.apk' $legacyPins @{ InApk = $unsigned28 } }
    Check 'legacy pins sign a minSdk 28 APK v2 with the old key' ($err -eq '' -and $script:mode -eq 'legacy') $err
    $err = Refusal { $script:mode = Sign 'rotated.apk' $rotPins $rotArgs }
    Check 'rotation pins sign v3 only with the new key and the lineage' ($err -eq '' -and $script:mode -eq 'rotation') $err
    Check 'the release password leaves the environment after signing' (-not $env:HOLLOW_ANDROID_RELEASE_KS_PASS)
    $rot = Get-ApkSignatureReport (T 'rotated.apk')
    Check 'the rotated APK has v3 only: no v1, v2 or v3.1' ($rot.Schemes['v3'] -and -not $rot.Schemes['v1'] -and -not $rot.Schemes['v2'] -and -not $rot.Schemes['v3.1'])
    Check 'the rotated APK has one signer, the new key (what fdroidserver reads)' (@($rot.Certs).Count -eq 1 -and $rot.Certs[0] -eq $newCert)
    $rl = Get-AndroidLineage (T 'rotated.apk')
    Check 'the rotated APK carries the lineage old -> new' ($rl.Count -eq 2 -and $rl[0].Sha256 -eq $oldCert -and $rl[1].Sha256 -eq $newCert)
    Check 'signing leaves no partial file' (-not (Test-Path (T 'legacy.apk.partial')) -and -not (Test-Path (T 'rotated.apk.partial')))

    # --- the release password is typed, never read from the environment ---
    $env:HOLLOW_ANDROID_RELEASE_KS_PASS = 'android'
    $noPass = RotWith @{}
    $noPass.Remove('ReleaseKsPassword')
    $err = Refusal { Sign 'nopass.apk' $rotPins $noPass }
    Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue
    Check 'rotation without a typed password stops, whatever the environment holds' ($err -match 'typed' -and -not (Test-Path (T 'nopass.apk'))) $err

    # --- wrong keys ---
    $err = Refusal { Assert-AndroidApkSignature (T 'legacy.apk') (Read-AndroidSigningPins $rotPins) }
    Check 'rotation pins refuse an old-key-only APK' ($err -match 'v1 or v2') $err
    $err = Refusal { Assert-AndroidApkSignature (T 'rotated.apk') (Read-AndroidSigningPins $legacyPins) }
    Check 'legacy pins refuse a rotated APK' ($err -match 'no v2 signature|carries a v3 signature') $err
    $err = Refusal { Assert-AndroidApkSignature (T 'rotated.apk') (Read-AndroidSigningPins $wrongNewPins) }
    Check 'a different release key is refused' ($err -match 'expected') $err
    Stale 'stranger.apk'
    $err = Refusal { Sign 'stranger.apk' $legacyPins @{ OldKeystore = (T 'stranger.p12') } }
    Check 'a regenerated debug key is refused, nothing left at the output' ($err -match 'expected' -and -not (Test-Path (T 'stranger.apk')) -and -not (Test-Path (T 'stranger.apk.partial'))) $err
    $err = Refusal { Sign 'stranger-rot.apk' $rotPins (RotWith @{ ReleaseKeystore = (T 'stranger.p12'); ReleaseKeyAlias = 'androiddebugkey' }) }
    Check 'a release keystore outside the lineage is refused' ($err -ne '' -and -not (Test-Path (T 'stranger-rot.apk'))) $err

    # --- stale outputs never survive a refusal ---
    Stale 'stale-missing.apk'
    $err = Refusal { Sign 'stale-missing.apk' $legacyPins @{ OldKeystore = (T 'no-such.keystore') } }
    Check 'a refusal before signing removes a stale output' ($err -match 'missing' -and -not (Test-Path (T 'stale-missing.apk'))) $err
    Stale 'stale-cfg.apk'
    $err = Refusal { Sign 'stale-cfg.apk' $legacyPins $rotArgs }
    Check 'a configuration refusal removes a stale output' ($err -match "no 'new' pin" -and -not (Test-Path (T 'stale-cfg.apk'))) $err

    # --- wrong schemes ---
    function Raw-Sign([string]$out, [string[]]$a, [string]$in = $unsigned28) {
        $r = Invoke-AndroidTool $script:ApkSigner (@('sign', '--in', $in, '--out', (T $out)) + $a)
        if ($r.Code -ne 0) { throw "raw sign failed: $($r.Lines -join ' ')" }
        return (T $out)
    }
    $oldKs = @('--ks', (T 'old.p12'), '--ks-pass', 'pass:android')
    $nextKs = @('--next-signer', '--ks', (T 'new.p12'), '--ks-pass', 'pass:android')
    $newKs = @('--ks', (T 'new.p12'), '--ks-pass', 'pass:android')
    $v3Only = @('--v1-signing-enabled', 'false', '--v2-signing-enabled', 'false', '--rotation-min-sdk-version', '28')
    $v31 = Raw-Sign 'v31.apk' (@('--v1-signing-enabled', 'false', '--v2-signing-enabled', 'false', '--lineage', $lineage) + $oldKs + $nextKs)
    $err = Refusal { Assert-AndroidApkSignature $v31 (Read-AndroidSigningPins $rotPins) }
    Check 'rotation only for Android 13+ (v3.1) is refused' ($err -match 'v3\.1') $err
    $withV2 = Raw-Sign 'with-v2.apk' (@('--v1-signing-enabled', 'false', '--v2-signing-enabled', 'true', '--rotation-min-sdk-version', '28', '--lineage', $lineage) + $oldKs + $nextKs)
    $err = Refusal { Assert-AndroidApkSignature $withV2 (Read-AndroidSigningPins $rotPins) }
    Check 'a rotated APK that also carries v2 by the old key (two signers) is refused' ($err -match 'v1 or v2') $err
    $withV1 = Raw-Sign 'with-v1.apk' (@('--v1-signing-enabled', 'true', '--v2-signing-enabled', 'false', '--rotation-min-sdk-version', '28', '--lineage', $lineage) + $oldKs + $nextKs)
    $err = Refusal { Assert-AndroidApkSignature $withV1 (Read-AndroidSigningPins $rotPins) }
    Check 'a rotated APK that also carries a v1 (JAR) signature is refused' ($err -match 'v1 or v2') $err
    $min24 = Raw-Sign 'min24.apk' ($v3Only + @('--lineage', $lineage) + $newKs) $unsigned
    $err = Refusal { Assert-AndroidApkSignature $min24 (Read-AndroidSigningPins $rotPins) }
    Check 'a v3-only APK with minSdk 24 is refused' ($err -match 'minSdkVersion 24') $err
    $twoV2 = Raw-Sign 'two-v2.apk' (@('--v1-signing-enabled', 'false', '--v3-signing-enabled', 'false') + $oldKs + @('--next-signer', '--ks', (T 'stranger.p12'), '--ks-pass', 'pass:android')) $unsigned
    $err = Refusal { Assert-AndroidApkSignature $twoV2 (Read-AndroidSigningPins $legacyPins) }
    Check 'a second v2 signer beside the old key is refused' ($err -match 'signed by') $err
    $noLineage = Raw-Sign 'newonly.apk' ($v3Only + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $noLineage (Read-AndroidSigningPins $rotPins) }
    Check 'the new key alone, v3 only without the lineage, is refused' ($err -match 'lineage') $err

    # --- wrong lineages ---
    $err = Refusal { Sign 'rb.apk' $rotPins (RotWith @{ Lineage = $rollbackLineage }) }
    Check 'a lineage giving the old key rollback is refused before signing' ($err -match 'rollback\.lineage lineage: .*rollback') $err
    $rbApk = Raw-Sign 'rb-raw.apk' ($v3Only + @('--lineage', $rollbackLineage) + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $rbApk (Read-AndroidSigningPins $rotPins) }
    Check 'an APK whose lineage gives the old key rollback is refused' ($err -match 'rollback') $err
    $err = Refusal { Sign 'nd.apk' $rotPins (RotWith @{ Lineage = $noDataLineage }) }
    Check 'a lineage without installed data is refused before signing' ($err -match 'nodata\.lineage lineage: .*installed-data') $err
    $err = Refusal { Sign 'perm.apk' $rotPins (RotWith @{ Lineage = $permLineage }) }
    Check 'a lineage taking the permission capability from the old key is refused (it fails the upgrade)' ($err -match 'perm\.lineage lineage: .*permission') $err
    $err = Refusal { Sign 'uid.apk' $rotPins (RotWith @{ Lineage = $uidLineage }) }
    Check 'a lineage giving the old key the shared-uid capability is refused' ($err -match 'uid\.lineage lineage: .*shared-uid') $err
    $err = Refusal { Sign 'auth.apk' $rotPins (RotWith @{ Lineage = $authLineage }) }
    Check 'a lineage giving the old key the auth capability is refused' ($err -match 'auth\.lineage lineage: .*auth') $err
    $defApk = Raw-Sign 'default-raw.apk' ($v3Only + @('--lineage', $defaultLineage) + $newKs)
    $err = Refusal { Assert-AndroidApkSignature $defApk (Read-AndroidSigningPins $rotPins) }
    Check "an APK on apksigner's default lineage (old key keeps shared-uid and auth) is refused" ($err -match 'shared-uid|auth') $err
    $err = Refusal { Assert-AndroidLineage (Get-AndroidLineage $reversedLineage) (Read-AndroidSigningPins $rotPins) 'reversed' }
    Check 'a reversed lineage is refused' ($err -match 'expected') $err

    # --- alignment (16 KB page devices map stored native libraries in place) ---
    $za = Invoke-AndroidTool $script:ZipAlign @('-c', '-P', '16', '4', (T 'rotated.apk'))
    Check 'the signed APK passes zipalign -c -P 16 4' ($za.Code -eq 0) ($za.Lines -join ' ')
    $err = Refusal { Sign 'lib16k-signed.apk' $legacyPins @{ InApk = $lib16k } }
    Check 'an APK with a 16 KB aligned native library signs' ($err -eq '') $err
    Stale 'lib4k-signed.apk'
    $err = Refusal { Sign 'lib4k-signed.apk' $legacyPins @{ InApk = $lib4k } }
    Check 'an APK with a native library only 4 KB aligned is refused, not realigned' ($err -match '16 KB' -and -not (Test-Path (T 'lib4k-signed.apk'))) $err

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

    # --- pins come from the commit, never an edited working copy ---
    function Invoke-TestGit([string]$dir, [string[]]$a) {
        $r = Invoke-AndroidTool (Get-GitExe) (@('-C', $dir, '-c', 'user.name=selftest', '-c', 'user.email=selftest@invalid', '-c', 'commit.gpgsign=false', '-c', 'core.autocrlf=false') + $a)
        if ($r.Code -ne 0) { throw "git $($a -join ' ') failed: $($r.Lines -join ' ')" }
    }
    function New-PinRepo([string]$name, [string[]]$lines) {
        $d = T $name
        New-Item -ItemType Directory -Force (Join-Path $d 'android') | Out-Null
        Invoke-TestGit $d @('init', '-q')
        [System.IO.File]::WriteAllLines((Join-Path $d 'android/signing_pins.txt'), $lines)
        [System.IO.File]::WriteAllText((Join-Path $d 'pubspec.yaml'), "version: 9.9.9+7`n")
        Invoke-TestGit $d @('add', 'android/signing_pins.txt', 'pubspec.yaml')
        Invoke-TestGit $d @('commit', '-q', '-m', 'pins')
        return $d
    }
    $legacyRepo = New-PinRepo 'repo-legacy' (New-PinLines $oldCert '')
    $editedRepo = New-PinRepo 'repo-edited' (New-PinLines $oldCert '')
    $rotRepo = New-PinRepo 'repo-rot' (New-PinLines $oldCert $newCert)
    $script:cp = $null
    $err = Refusal { $script:cp = Read-CommittedAndroidPins $rotRepo }
    Check 'committed pins read' ($err -eq '' -and $script:cp.Old -eq $oldCert -and $script:cp.New -eq $newCert) $err
    [System.IO.File]::WriteAllLines((Join-Path $editedRepo 'android/signing_pins.txt'), (New-PinLines $oldCert $strangerCert))
    $err = Refusal { Read-CommittedAndroidPins $editedRepo }
    Check 'a working copy pin file differing from HEAD is refused' ($err -match 'differs') $err
    Invoke-TestGit $editedRepo @('add', 'android/signing_pins.txt')
    $err = Refusal { Read-CommittedAndroidPins $editedRepo }
    Check 'a staged but uncommitted pin file is refused' ($err -match 'differs') $err
    $real = Read-CommittedAndroidPins $repo
    Check 'the committed old pin is the key of every APK to 0.15' ($real.Old -ceq 'b18fce373d9dabc8b8fbb08286baa87b262295be738471e22321854b1c5a2ff8')
    $realWc = Read-AndroidSigningPins (Join-Path $repo 'android/signing_pins.txt')
    Check 'the working copy old pin is the same' ($realWc.Old -ceq 'b18fce373d9dabc8b8fbb08286baa87b262295be738471e22321854b1c5a2ff8')

    # --- build_release step 6 ---
    function Step6([string]$dir, [string]$pins, [hashtable]$opt = @{}) {
        $out = T $dir
        New-Item -ItemType Directory -Force $out | Out-Null
        foreach ($n in @('hollow-9.9.9-android.apk', 'hollow-9.9.9-android.apk.partial', 'hollow-9.9.9-android-unsigned.apk')) {
            [System.IO.File]::WriteAllText((Join-Path $out $n), 'STALE')
        }
        $cfg = @{ ANDROID_OLD_KEYSTORE = (T 'old.p12') }
        if ($opt.Cfg) { foreach ($k in $opt.Cfg.Keys) { $cfg[$k] = $opt.Cfg[$k] } }
        $built = if ($opt.Built) { $opt.Built } else { $unsigned }
        $p = @{ Repo = $repo; BuiltApk = $built; OutDir = $out; Tag = '9.9.9'; Pins = (Read-AndroidSigningPins $pins); Config = $cfg }
        if ($opt.SkipSign) { $p.SkipSign = $true }
        $script:step = $null
        $e = Refusal { $script:step = Invoke-AndroidReleaseStep @p }
        $left = @(Get-ChildItem -LiteralPath $out -File | ForEach-Object { $_.Name } | Sort-Object)
        return @{ Err = $e; Left = ($left -join ','); Step = $script:step }
    }
    $s = Step6 'out-missing' $legacyPins @{ Built = (T 'no-such-build.apk') }
    Check 'step 6 without a built APK stops and leaves no APK' ($s.Err -match 'no APK' -and $s.Left -eq '') "$($s.Err) [$($s.Left)]"
    $s = Step6 'out-skip' $legacyPins @{ SkipSign = $true }
    Check 'step 6 -SkipSign leaves only the unsigned APK' ($s.Err -eq '' -and $s.Left -eq 'hollow-9.9.9-android-unsigned.apk' -and $s.Step.Mode -eq 'unsigned') "$($s.Err) [$($s.Left)]"
    $s = Step6 'out-rot' $rotPins
    Check 'step 6 with a new pin leaves only the unsigned APK for the signing command' ($s.Err -eq '' -and $s.Left -eq 'hollow-9.9.9-android-unsigned.apk' -and $s.Step.Mode -eq 'awaiting-release-key') "$($s.Err) [$($s.Left)]"
    $s = Step6 'out-legacy' $legacyPins
    Check 'step 6 with only the old pin signs with the old key' ($s.Err -eq '' -and $s.Left -eq 'hollow-9.9.9-android.apk' -and $s.Step.Mode -eq 'legacy') "$($s.Err) [$($s.Left)]"
    $s = Step6 'out-refused' $legacyPins @{ Cfg = @{ ANDROID_OLD_KEYSTORE = (T 'stranger.p12') } }
    Check 'step 6 refusing a key leaves no APK' ($s.Err -match 'expected' -and $s.Left -eq '') "$($s.Err) [$($s.Left)]"

    $gradle = [System.IO.File]::ReadAllText((Join-Path $repo 'android/app/build.gradle.kts'))
    Check 'the app is built with minSdk 28 (v3-only releases)' ($gradle -match '(?m)^\s*minSdk = 28\s*$')
    $br = [System.IO.File]::ReadAllText((Join-Path $repo 'scripts/build_release.ps1'))
    $clear = $br.IndexOf('Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS')
    Check 'build_release.ps1 drops the release password from its environment before step 1' ($clear -gt 0 -and $clear -lt $br.IndexOf('# --- 1. Build'))
    Check 'build_release.ps1 never prompts and signs only through the step function on committed pins' (
        $br -notmatch 'Read-Host' -and $br -match 'Invoke-AndroidReleaseStep' -and $br -match 'Read-CommittedAndroidPins' -and $br -notmatch 'Invoke-AndroidReleaseSign')
    $wipe = $br.IndexOf('Remove-AndroidReleaseOutputs $outDir $Tag')
    Check 'build_release.ps1 step 6 deletes earlier APKs before the Gradle build' ($wipe -gt 0 -and $wipe -lt $br.IndexOf('flutter build apk --release 2>&1'))

    # --- the signing command Vitalik runs in his own terminal ---
    $hostExe = (Get-Process -Id $PID).Path
    $cmd = Join-Path $PSScriptRoot 'android_sign_release.ps1'
    function Run-Command([string]$apk, [string]$r) {
        $ErrorActionPreference = 'Continue'
        $o = @('' | & $hostExe -NoProfile -NonInteractive -File $cmd -Apk $apk -Repo $r 2>&1 | ForEach-Object { "$_" })
        return @{ Code = $LASTEXITCODE; Text = ($o -join ' ') }
    }
    $cmdOut = T 'cmd-out'
    New-Item -ItemType Directory -Force $cmdOut | Out-Null
    $cmdIn = Join-Path $cmdOut 'hollow-9.9.9-android-unsigned.apk'
    Copy-Item -LiteralPath (New-Apk 'code70.apk' $false '' 28 70) -Destination $cmdIn
    $c = Run-Command (Join-Path $cmdOut 'hollow-9.9.9.apk') $rotRepo
    Check 'the signing command refuses an APK not named hollow-<tag>-android-unsigned.apk' ($c.Code -ne 0 -and $c.Text -match 'android-unsigned') $c.Text
    $c = Run-Command $cmdIn $legacyRepo
    Check 'the signing command refuses while no new pin is committed' ($c.Code -ne 0 -and $c.Text -match "no 'new' pin") $c.Text
    $c = Run-Command $cmdIn $repo
    Check "the signing command refuses a version code that is not this commit's" ($c.Code -ne 0 -and $c.Text -match 'has the version code 70') $c.Text
    [System.IO.File]::WriteAllText((Join-Path $cmdOut 'hollow-9.9.9-android.apk'), 'STALE')
    $c = Run-Command $cmdIn $rotRepo
    Check 'the signing command refuses without a terminal, before any prompt' ($c.Code -ne 0 -and $c.Text -match 'own terminal') $c.Text
    Check 'the signing command removes a stale signed APK before it asks' (-not (Test-Path (Join-Path $cmdOut 'hollow-9.9.9-android.apk')) -and (Test-Path $cmdIn))
} finally {
    if ($null -ne $savedPass) { $env:HOLLOW_ANDROID_RELEASE_KS_PASS = $savedPass } else { Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue }
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
if ($script:Failed.Count -gt 0) {
    Write-Host "$($script:Passed) passed, $($script:Failed.Count) FAILED: $($script:Failed -join '; ')" -ForegroundColor Red
    exit 1
}
Write-Host "all $($script:Passed) checks passed" -ForegroundColor Green
