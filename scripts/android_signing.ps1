# Android release signing: signs the unsigned release APK Gradle builds and refuses to
# hand back an APK whose certificates differ from android/signing_pins.txt. Dot-sourced
# by build_release.ps1; self-test scripts/android_signing_selftest.ps1; the key ceremony
# and its irreversible points are in the release skill.
# Windows PowerShell 5.1: no pwsh-only syntax.
#
# Two modes, chosen by the pin file alone (never by what the build machine has):
# - no `new` pin (until the ceremony): v2 only, by the old key, as every APK to 0.15;
# - a `new` pin: APK Signature Scheme v3 key rotation. v2 stays on the OLD key, so
#   Android 7 to 8.1 (which never read v3) still accept the update; v3 carries the NEW
#   key and the lineage old -> new, so Android 9+ moves the installed app to the new key
#   and from then on refuses an APK the old key alone signed (the old signer has no
#   rollback capability). apksigner signs v1/v2 with the OLDEST signer in the lineage,
#   so both keys sign every release for as long as Android 7 to 8.1 are supported.

$script:AndroidRotationMinSdk = 28

function Get-AndroidSdkDir([string]$Repo) {
    foreach ($v in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT)) {
        if ($v -and (Test-Path -LiteralPath $v)) { return $v }
    }
    # Flutter writes sdk.dir here on every build host (escaped: C\:\\Users\\...).
    $props = Join-Path $Repo 'android/local.properties'
    if (Test-Path -LiteralPath $props) {
        foreach ($l in Get-Content -LiteralPath $props) {
            if ($l -match '^\s*sdk\.dir\s*=\s*(.+)$') {
                $dir = $Matches[1].Trim().Replace('\:', ':').Replace('\\', '\')
                if (Test-Path -LiteralPath $dir) { return $dir }
            }
        }
    }
    foreach ($d in @((Join-Path $HOME 'Library/Android/sdk'), (Join-Path $HOME 'Android/Sdk'), (Join-Path $HOME 'AppData/Local/Android/Sdk'))) {
        if (Test-Path -LiteralPath $d) { return $d }
    }
    throw 'no Android SDK found: set ANDROID_HOME'
}

function Test-WindowsHost { return [System.IO.Path]::DirectorySeparatorChar -eq '\' }

# The newest installed build-tools; 33 is the first apksigner with --rotation-min-sdk-version.
function Get-AndroidBuildTools([string]$Sdk) {
    $exe = if (Test-WindowsHost) { 'apksigner.bat' } else { 'apksigner' }
    $found = @(Get-ChildItem -LiteralPath (Join-Path $Sdk 'build-tools') -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^[0-9]+\.[0-9]+\.[0-9]+$' -and (Test-Path -LiteralPath (Join-Path $_.FullName $exe)) } |
            Sort-Object { [version]$_.Name } -Descending)
    if ($found.Count -eq 0) { throw "no build-tools with $exe under $Sdk" }
    if (([version]$found[0].Name).Major -lt 33) { throw "build-tools $($found[0].Name) is too old for key rotation; install 33 or newer" }
    return $found[0].FullName
}

function Get-AndroidJavaHome {
    $java = if (Test-WindowsHost) { 'bin/java.exe' } else { 'bin/java' }
    $candidates = @($env:JAVA_HOME,
        'C:/Program Files/Android/Android Studio/jbr',
        '/Applications/Android Studio.app/Contents/jbr/Contents/Home',
        '/opt/android-studio/jbr')
    foreach ($c in $candidates) {
        # Path.Combine, not Join-Path: Join-Path refuses another OS's drive (C:/ on a Mac).
        if ($c -and (Test-Path -LiteralPath ([System.IO.Path]::Combine($c, $java)))) { return $c }
    }
    throw 'no JDK for apksigner: set JAVA_HOME (Android Studio ships one as jbr)'
}

# Runs a build-tools program; returns @{ Code; Lines } with stderr folded in. The JDK's
# own WARNING lines are dropped. EAP is Continue here: under Stop, Windows PowerShell 5.1
# turns a redirected native stderr line into a terminating error.
function Invoke-AndroidTool([string]$Tool, [string[]]$ToolArgs) {
    $ErrorActionPreference = 'Continue'
    $savedJava = $env:JAVA_HOME
    $env:JAVA_HOME = $script:AndroidJavaHome
    try {
        $out = @(& $Tool @ToolArgs 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
    } finally { $env:JAVA_HOME = $savedJava }
    $lines = @($out | Where-Object { $_ -notmatch '^WARNING: (A restricted method|java\.lang\.System::|Use --enable-native-access|Restricted methods)' })
    return @{ Code = $code; Lines = $lines }
}

function Initialize-AndroidSigningTools([string]$Repo) {
    $sdk = Get-AndroidSdkDir $Repo
    $bt = Get-AndroidBuildTools $sdk
    $script:AndroidJavaHome = Get-AndroidJavaHome
    $ext = if (Test-WindowsHost) { '.bat' } else { '' }
    $script:ApkSigner = Join-Path $bt "apksigner$ext"
    return $bt
}

# android/signing_pins.txt: `old <sha256>` once, `new <sha256>` at most once.
function Read-AndroidSigningPins([string]$File) {
    $pins = @{ Old = $null; New = $null }
    foreach ($l in Get-Content -LiteralPath $File) {
        $t = $l.Trim()
        if ($t -eq '' -or $t.StartsWith('#')) { continue }
        if ($t -cnotmatch '^(old|new)\s+([0-9a-f]{64})$') { throw "unreadable line in ${File}: $t" }
        $key = if ($Matches[1] -eq 'old') { 'Old' } else { 'New' }
        if ($pins[$key]) { throw "two '$($Matches[1])' pins in $File" }
        $pins[$key] = $Matches[2]
    }
    if (-not $pins.Old) { throw "no 'old' pin in $File" }
    if ($pins.New -eq $pins.Old) { throw "the 'new' pin equals the 'old' one in $File" }
    return $pins
}

# `apksigner verify --print-certs -v`, parsed. Extra args narrow the platform range.
function Get-ApkSignatureReport([string]$Apk, [string[]]$Extra = @()) {
    $r = Invoke-AndroidTool $script:ApkSigner (@('verify', '--print-certs', '-v') + $Extra + @($Apk))
    $rep = @{ Code = $r.Code; Verifies = $false; Schemes = @{}; Certs = @(); Text = ($r.Lines -join "`n") }
    foreach ($l in $r.Lines) {
        if ($l -ceq 'Verifies') { $rep.Verifies = $true }
        if ($l -match '^Verified using (v[0-9.]+) scheme .*: (true|false)$') { $rep.Schemes[$Matches[1]] = ($Matches[2] -eq 'true') }
        if ($l -match '^Signer #[0-9]+ certificate SHA-256 digest: ([0-9a-f]{64})$') { $rep.Certs += $Matches[1] }
    }
    return $rep
}

# `apksigner lineage --print-certs` of a lineage file or a signed APK, oldest first.
function Get-AndroidLineage([string]$Path) {
    $r = Invoke-AndroidTool $script:ApkSigner @('lineage', '--in', $Path, '--print-certs')
    $signers = @()
    $cur = $null
    foreach ($l in $r.Lines) {
        if ($l -match '^Signer #[0-9]+ in lineage certificate SHA-256 digest: ([0-9a-f]{64})$') {
            $cur = @{ Sha256 = $Matches[1]; InstalledData = $null; Rollback = $null }
            $signers += $cur
        } elseif ($cur -and $l -match '^Has installed data capability\s*: (true|false)$') {
            $cur.InstalledData = ($Matches[1] -eq 'true')
        } elseif ($cur -and $l -match '^Has rollback capability\s*: (true|false)$') {
            $cur.Rollback = ($Matches[1] -eq 'true')
        }
    }
    if ($r.Code -ne 0 -or $signers.Count -eq 0) { throw "no signing lineage in ${Path}: $($r.Lines -join ' ')" }
    return , $signers
}

# The lineage is exactly old -> new. The old signer keeps INSTALLED DATA (else Android 9+
# would refuse the update over an install the old key made) and has NO rollback (else an
# APK the old key alone signs would still update an app that moved to the new key).
function Assert-AndroidLineage($Signers, $Pins, [string]$What) {
    $got = @($Signers | ForEach-Object { $_.Sha256 }) -join ' -> '
    if ($Signers.Count -ne 2 -or $Signers[0].Sha256 -ne $Pins.Old -or $Signers[1].Sha256 -ne $Pins.New) {
        throw "$What lineage is $got, expected $($Pins.Old) -> $($Pins.New)"
    }
    if ($Signers[0].InstalledData -ne $true) { throw "$What lineage: the old signer lacks the installed-data capability" }
    if ($Signers[0].Rollback -ne $false) { throw "$What lineage: the old signer must not hold the rollback capability" }
}

function Assert-OneCert($Report, [string]$Want, [string]$What) {
    if ($Report.Code -ne 0 -or -not $Report.Verifies) { throw "$What does not verify:`n$($Report.Text)" }
    $certs = @($Report.Certs)
    if ($certs.Count -ne 1 -or $certs[0] -ne $Want) { throw "$What is signed by $($certs -join ', '), expected $Want" }
}

# Throws unless the APK is signed exactly as the pins say. Returns 'rotation' or 'legacy'.
function Assert-AndroidApkSignature([string]$Apk, $Pins) {
    $all = Get-ApkSignatureReport $Apk
    if ($all.Code -ne 0 -or -not $all.Verifies) { throw "$Apk does not verify:`n$($all.Text)" }
    if ($all.Schemes['v2'] -ne $true) { throw "$Apk has no v2 signature (Android 7 to 8.1 need it)" }
    # Android 7 to 8.1 read v2 only: it must be the key every earlier APK carries.
    Assert-OneCert (Get-ApkSignatureReport $Apk @('--max-sdk-version', '27')) $Pins.Old "$Apk on Android 7 to 8.1 (v2)"
    if (-not $Pins.New) {
        if ($all.Schemes['v3'] -or $all.Schemes['v3.1']) { throw "$Apk carries a v3 signature but no 'new' pin exists" }
        Assert-OneCert $all $Pins.Old "$Apk"
        return 'legacy'
    }
    if ($all.Schemes['v3'] -ne $true) { throw "$Apk has no v3 signature: the key rotation is missing" }
    # A v3.1 block means rotation only on Android 13+, leaving 9 to 12 on the old key.
    if ($all.Schemes['v3.1']) { throw "$Apk rotates in a v3.1 block; sign with --rotation-min-sdk-version $($script:AndroidRotationMinSdk)" }
    Assert-OneCert (Get-ApkSignatureReport $Apk @('--min-sdk-version', "$($script:AndroidRotationMinSdk)", '--max-sdk-version', "$($script:AndroidRotationMinSdk)")) $Pins.New "$Apk on Android 9 (v3)"
    Assert-OneCert $all $Pins.New "$Apk on current Android"
    Assert-AndroidLineage (Get-AndroidLineage $Apk) $Pins "$Apk"
    return 'rotation'
}

# One --ks-pass value: an env var's NAME when set (apksigner reads it there, so the
# password never sits on a command line), else the given fallback.
function Get-KsPassArg([string]$EnvName, [string]$Fallback) {
    if ([Environment]::GetEnvironmentVariable($EnvName)) { return "env:$EnvName" }
    return $Fallback
}

# Signs $InApk into $OutApk the way the pins demand and verifies the result; a failed
# check deletes $OutApk. The old key's password defaults to the public Android debug one
# (`android`; that key's secrecy is the file). The release key's password comes from
# HOLLOW_ANDROID_RELEASE_KS_PASS or is asked for here, typed live like the Certum PIN.
function Invoke-AndroidReleaseSign {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$InApk,
        [Parameter(Mandatory)][string]$OutApk,
        [Parameter(Mandatory)][string]$PinFile,
        [Parameter(Mandatory)][string]$OldKeystore,
        [string]$OldKeyAlias = 'androiddebugkey',
        [string]$ReleaseKeystore,
        [string]$ReleaseKeyAlias,
        [string]$Lineage,
        # The emulator upgrade proof signs a debuggable probe build with TEST keys; a
        # release never passes this.
        [switch]$AllowDebuggable
    )
    $pins = Read-AndroidSigningPins $PinFile
    $null = Initialize-AndroidSigningTools $Repo
    $rotate = [bool]$pins.New
    if (-not $rotate -and ($ReleaseKeystore -or $Lineage)) {
        throw "a release key is configured but $PinFile has no 'new' pin: pin its certificate first (the release skill)"
    }
    if ($rotate -and -not ($ReleaseKeystore -and $ReleaseKeyAlias -and $Lineage)) {
        throw "$PinFile pins a release key, so the release keystore, its alias and the lineage must all be configured"
    }
    foreach ($f in @($InApk, $OldKeystore) + $(if ($rotate) { @($ReleaseKeystore, $Lineage) } else { @() })) {
        if (-not (Test-Path -LiteralPath $f)) { throw "missing: $f" }
    }
    if ($rotate) { Assert-AndroidLineage (Get-AndroidLineage $Lineage) $pins "$Lineage" }

    $common = @('sign', '--in', $InApk, '--out', $OutApk,
        '--v1-signing-enabled', 'false', '--v2-signing-enabled', 'true',
        '--v4-signing-enabled', 'false',
        '--debuggable-apk-permitted', $(if ($AllowDebuggable) { 'true' } else { 'false' }))
    $old = @('--ks', $OldKeystore, '--ks-key-alias', $OldKeyAlias,
        '--ks-pass', (Get-KsPassArg 'HOLLOW_ANDROID_OLD_KS_PASS' 'pass:android'))
    $asked = $false
    try {
        if ($rotate) {
            if (-not $env:HOLLOW_ANDROID_RELEASE_KS_PASS) {
                $sec = Read-Host -AsSecureString "Password of the Android release keystore $ReleaseKeystore"
                $bstr = [Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec)
                try { $env:HOLLOW_ANDROID_RELEASE_KS_PASS = [Runtime.InteropServices.Marshal]::PtrToStringBSTR($bstr) }
                finally { [Runtime.InteropServices.Marshal]::ZeroFreeBSTR($bstr) }
                $asked = $true
            }
            $signArgs = $common + @('--v3-signing-enabled', 'true',
                '--rotation-min-sdk-version', "$($script:AndroidRotationMinSdk)",
                '--lineage', $Lineage) + $old + @('--next-signer',
                '--ks', $ReleaseKeystore, '--ks-key-alias', $ReleaseKeyAlias,
                '--ks-pass', 'env:HOLLOW_ANDROID_RELEASE_KS_PASS')
        } else {
            $signArgs = $common + @('--v3-signing-enabled', 'false') + $old
        }
        if (Test-Path -LiteralPath $OutApk) { Remove-Item -LiteralPath $OutApk -Force }
        $r = Invoke-AndroidTool $script:ApkSigner $signArgs
        if ($r.Code -ne 0) { throw "apksigner sign failed ($($r.Code)): $($r.Lines -join ' ')" }
        return (Assert-AndroidApkSignature $OutApk $pins)
    } catch {
        # apksigner can leave a partial file behind; nothing unverified stays at $OutApk.
        Remove-Item -LiteralPath $OutApk -Force -ErrorAction SilentlyContinue
        throw
    } finally {
        if ($asked) { Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue }
    }
}
