# Android release signing: signs the unsigned release APK Gradle builds and refuses to
# hand back an APK whose certificates differ from android/signing_pins.txt as committed.
# Dot-sourced by build_release.ps1 (step 6) and android_sign_release.ps1; self-test
# scripts/android_signing_selftest.ps1; the key ceremony and its irreversible points are in
# the release skill. Windows PowerShell 5.1: no pwsh-only syntax.
#
# Two modes, chosen by the committed pin file alone (never by what the build machine has):
# - no `new` pin (until the key ceremony): v2 only, by the old key (the PC's debug key), as
#   every APK to 0.15; build_release signs it itself (the old key's password is the public
#   `android`);
# - a `new` pin: APK Signature Scheme v3 ONLY, by the release key, carrying the lineage
#   old -> new, signed only by android_sign_release.ps1 in Vitalik's own terminal, where
#   the release keystore's password is typed. Android 9+ (minSdk 28) accepts the update
#   over an old-key install through the lineage and from then on refuses an APK the old key
#   alone signed (the old signer has no rollback capability). With no v1/v2 block the APK
#   has ONE signer, so F-Droid's reproducible developer-signed build, IzzyOnDroid and our
#   own download carry the same certificate (fdroidserver refuses an APK whose v2 and v3
#   certificates differ). Android 7 to 8.1 get no further update.

$script:AndroidRotationMinSdk = 28
$script:AndroidPinFile = 'android/signing_pins.txt'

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

# The newest installed build-tools. 35 is the first whose zipalign checks 16 KB pages (-P);
# apksigner has had --rotation-min-sdk-version since 33.
function Get-AndroidBuildTools([string]$Sdk) {
    $exe = if (Test-WindowsHost) { 'apksigner.bat' } else { 'apksigner' }
    $found = @(Get-ChildItem -LiteralPath (Join-Path $Sdk 'build-tools') -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^[0-9]+\.[0-9]+\.[0-9]+$' -and (Test-Path -LiteralPath (Join-Path $_.FullName $exe)) } |
            Sort-Object { [version]$_.Name } -Descending)
    if ($found.Count -eq 0) { throw "no build-tools with $exe under $Sdk" }
    if (([version]$found[0].Name).Major -lt 35) { throw "build-tools $($found[0].Name) is too old for key rotation and 16 KB alignment checks; install 35 or newer" }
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

# Runs a native program; returns @{ Code; Lines } with stderr folded in. The JDK's own
# WARNING lines are dropped. EAP is Continue here: under Stop, Windows PowerShell 5.1
# turns a redirected native stderr line into a terminating error.
function Invoke-AndroidTool([string]$Tool, [string[]]$ToolArgs) {
    $ErrorActionPreference = 'Continue'
    $savedJava = $env:JAVA_HOME
    if ($script:AndroidJavaHome) { $env:JAVA_HOME = $script:AndroidJavaHome }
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
    $zext = if (Test-WindowsHost) { '.exe' } else { '' }
    $script:ZipAlign = Join-Path $bt "zipalign$zext"
    $script:Aapt2 = Join-Path $bt "aapt2$zext"
    foreach ($t in @($script:ZipAlign, $script:Aapt2)) {
        if (-not (Test-Path -LiteralPath $t)) { throw "no $(Split-Path $t -Leaf) in $bt" }
    }
    return $bt
}

# android/signing_pins.txt: `old <sha256>` once, `new <sha256>` at most once.
function ConvertFrom-AndroidSigningPins([string[]]$Lines, [string]$Source) {
    $pins = @{ Old = $null; New = $null }
    foreach ($l in $Lines) {
        $t = $l.Trim()
        if ($t -eq '' -or $t.StartsWith('#')) { continue }
        if ($t -cnotmatch '^(old|new)\s+([0-9a-f]{64})$') { throw "unreadable line in ${Source}: $t" }
        $key = if ($Matches[1] -eq 'old') { 'Old' } else { 'New' }
        if ($pins[$key]) { throw "two '$($Matches[1])' pins in $Source" }
        $pins[$key] = $Matches[2]
    }
    if (-not $pins.Old) { throw "no 'old' pin in $Source" }
    if ($pins.New -eq $pins.Old) { throw "the 'new' pin equals the 'old' one in $Source" }
    return $pins
}

function Read-AndroidSigningPins([string]$File) {
    return (ConvertFrom-AndroidSigningPins @(Get-Content -LiteralPath $File) $File)
}

# git the program, never a function or alias of that name in the caller's session.
function Get-GitExe {
    $g = @(Get-Command git -CommandType Application -ErrorAction SilentlyContinue)
    if ($g.Count -eq 0) { throw 'git not found: the pins are read from the commit' }
    return $g[0].Source
}

# The pins as committed at HEAD. A working copy (or index) that differs is refused: the
# mode and the certificates a release may carry come from reviewed history, never from
# an edit lying in the build tree.
function Read-CommittedAndroidPins([string]$Repo) {
    $git = Get-GitExe
    $diff = Invoke-AndroidTool $git @('-C', $Repo, 'diff', '--quiet', 'HEAD', '--', $script:AndroidPinFile)
    if ($diff.Code -eq 1) { throw "$script:AndroidPinFile differs from HEAD in ${Repo}: commit or undo the change first" }
    if ($diff.Code -ne 0) { throw "git cannot compare $script:AndroidPinFile with HEAD in ${Repo}: $($diff.Lines -join ' ')" }
    $show = Invoke-AndroidTool $git @('-C', $Repo, 'show', "HEAD:$($script:AndroidPinFile)")
    if ($show.Code -ne 0) { throw "no committed $script:AndroidPinFile in ${Repo}: $($show.Lines -join ' ')" }
    return (ConvertFrom-AndroidSigningPins $show.Lines "HEAD:$($script:AndroidPinFile)")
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

# `apksigner lineage --print-certs` of a lineage file or a signed APK, oldest first, with
# each signer's capabilities ($null when apksigner did not print one).
function Get-AndroidLineage([string]$Path) {
    $r = Invoke-AndroidTool $script:ApkSigner @('lineage', '--in', $Path, '--print-certs')
    $caps = @{ 'installed data' = 'InstalledData'; 'shared UID' = 'SharedUid'; 'permission' = 'Permission'; 'rollback' = 'Rollback'; 'auth' = 'Auth' }
    $signers = @()
    $cur = $null
    foreach ($l in $r.Lines) {
        if ($l -match '^Signer #[0-9]+ in lineage certificate SHA-256 digest: ([0-9a-f]{64})$') {
            $cur = @{ Sha256 = $Matches[1]; InstalledData = $null; SharedUid = $null; Permission = $null; Rollback = $null; Auth = $null }
            $signers += $cur
        } elseif ($cur -and $l -match '^Has (installed data|shared UID|permission|rollback|auth) capability\s*: (true|false)$') {
            $cur[$caps[$Matches[1]]] = ($Matches[2] -eq 'true')
        }
    }
    if ($r.Code -ne 0 -or $signers.Count -eq 0) { throw "no signing lineage in ${Path}: $($r.Lines -join ' ')" }
    return , $signers
}

# The lineage is exactly old -> new, and the old signer keeps INSTALLED DATA and PERMISSION
# and nothing else. Installed data: else Android 9+ refuses the update over an install the
# old key made. Permission: Hollow declares its own permission (AndroidX's
# DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION), and Android 9+ lets the rotated APK redeclare
# it only if the old signer holds this capability, else INSTALL_FAILED_DUPLICATE_PERMISSION
# (seen on API 28, 31 and 37). No rollback: else an APK the old key alone signs would still
# update an app that moved to the new key. No shared-uid or auth: nothing else the old key
# signs shares Hollow's uid or acts as its authenticator.
function Assert-AndroidLineage($Signers, $Pins, [string]$What) {
    $got = @($Signers | ForEach-Object { $_.Sha256 }) -join ' -> '
    if ($Signers.Count -ne 2 -or $Signers[0].Sha256 -ne $Pins.Old -or $Signers[1].Sha256 -ne $Pins.New) {
        throw "$What lineage is $got, expected $($Pins.Old) -> $($Pins.New)"
    }
    $old = $Signers[0]
    if ($old.InstalledData -ne $true) { throw "$What lineage: the old signer lacks the installed-data capability" }
    if ($old.Rollback -ne $false) { throw "$What lineage: the old signer must not hold the rollback capability" }
    if ($old.Permission -ne $true) { throw "$What lineage: the old signer lacks the permission capability (Android 9+ would refuse the update with INSTALL_FAILED_DUPLICATE_PERMISSION)" }
    if ($old.SharedUid -ne $false) { throw "$What lineage: the old signer must not hold the shared-uid capability" }
    if ($old.Auth -ne $false) { throw "$What lineage: the old signer must not hold the auth capability" }
}

function Assert-OneCert($Report, [string]$Want, [string]$What) {
    if ($Report.Code -ne 0 -or -not $Report.Verifies) { throw "$What does not verify:`n$($Report.Text)" }
    $certs = @($Report.Certs)
    if ($certs.Count -ne 1 -or $certs[0] -ne $Want) { throw "$What is signed by $($certs -join ', '), expected $Want" }
}

# True when the zip holds JAR (v1) signature files.
function Test-ApkHasJarSignature([string]$Apk) {
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead($Apk)
    try {
        foreach ($e in $zip.Entries) {
            if ($e.FullName -match '^META-INF/[^/]+\.(SF|RSA|DSA|EC)$') { return $true }
        }
        return $false
    } finally { $zip.Dispose() }
}

# The APK's minSdkVersion, from its binary manifest.
function Get-AndroidApkMinSdk([string]$Apk) {
    $r = Invoke-AndroidTool $script:Aapt2 @('dump', 'badging', $Apk)
    foreach ($l in $r.Lines) { if ($l -match "^minSdkVersion:'([0-9]+)'$") { return [int]$Matches[1] } }
    throw "no minSdkVersion in ${Apk}: $($r.Lines | Select-Object -First 3)"
}

# What the binary manifest and the lib/ folders say the APK is.
function Get-AndroidApkIdentity([string]$Apk) {
    $r = Invoke-AndroidTool $script:Aapt2 @('dump', 'badging', $Apk)
    $id = @{ Package = ''; VersionCode = ''; VersionName = ''; Abis = @() }
    foreach ($l in $r.Lines) {
        if ($l -cmatch "^package: name='([^']*)' versionCode='([^']*)' versionName='([^']*)'") {
            $id.Package = $Matches[1]; $id.VersionCode = $Matches[2]; $id.VersionName = $Matches[3]
        } elseif ($l -cmatch '^(alt-)?native-code:') {
            $id.Abis += @([regex]::Matches($l, "'([^']+)'") | ForEach-Object { $_.Groups[1].Value })
        }
    }
    if ($r.Code -ne 0 -or -not $id.Package) { throw "aapt2 reads no package in ${Apk}: $($r.Lines | Select-Object -First 3)" }
    return $id
}

# The last digit of an F-Droid version code; android/app/build.gradle.kts writes it.
$script:FdroidAbiDigit = [ordered]@{ 'armeabi-v7a' = 1; 'arm64-v8a' = 2; 'x86_64' = 4 }

# pubspec.yaml's version as committed at HEAD: @{ Name; Build }.
function Read-CommittedVersion([string]$Repo, [string]$Rev = 'HEAD') {
    $show = Invoke-AndroidTool (Get-GitExe) @('-C', $Repo, 'show', "${Rev}:pubspec.yaml")
    foreach ($l in $show.Lines) {
        if ($show.Code -eq 0 -and $l -match '^version:\s*([0-9]+\.[0-9]+\.[0-9]+)\+([0-9]+)\s*$') { return @{ Name = $Matches[1]; Build = [int]$Matches[2] } }
    }
    throw "no version X.Y.Z+N in ${Rev}:pubspec.yaml of $Repo"
}

# The version code this commit's APK carries: the website's without an ABI, else F-Droid's.
function Get-CommittedVersionCode([string]$Repo, [string]$Abi) {
    $digit = if ($Abi) { $script:FdroidAbiDigit[$Abi] } else { 0 }
    return 10 * (Read-CommittedVersion $Repo).Build + $digit
}

# Throws unless the APK is Hollow, of the version committed at HEAD, for this one ABI.
# F-Droid's build machines make these APKs, so a wrong file looks as good as the right one.
function Assert-FdroidApk([string]$Repo, [string]$Apk, [string]$Abi) {
    $version = Read-CommittedVersion $Repo
    $id = Get-AndroidApkIdentity $Apk
    $got = "$($id.Package) $($id.VersionName) code $($id.VersionCode) $($id.Abis -join '+')"
    $want = "com.anonlisten.hollow $($version.Name) code $(Get-CommittedVersionCode $Repo $Abi) $Abi"
    if ($got -cne $want) { throw "$Apk is `"$got`", this commit's is `"$want`"" }
    return $got
}

# Throws unless the APK is signed exactly as the pins say. Returns 'rotation' or 'legacy'.
function Assert-AndroidApkSignature([string]$Apk, $Pins) {
    $all = Get-ApkSignatureReport $Apk
    if ($all.Code -ne 0 -or -not $all.Verifies) { throw "$Apk does not verify:`n$($all.Text)" }
    if (-not $Pins.New) {
        if ($all.Schemes['v2'] -ne $true) { throw "$Apk has no v2 signature" }
        if ($all.Schemes['v3'] -or $all.Schemes['v3.1']) { throw "$Apk carries a v3 signature but no 'new' pin exists" }
        Assert-OneCert $all $Pins.Old "$Apk"
        return 'legacy'
    }
    # One signer for every channel: a v1 or v2 block would carry a second certificate.
    # apksigner skips v1/v2 when the APK's minSdk is 28 and v3 is present, so the v2 check
    # asks for Android 7 too, and JAR signature files are looked for in the zip itself.
    $low = Get-ApkSignatureReport $Apk @('--min-sdk-version', '24')
    if ($all.Schemes['v1'] -or $all.Schemes['v2'] -or $low.Schemes['v1'] -or $low.Schemes['v2'] -or (Test-ApkHasJarSignature $Apk)) {
        throw "$Apk carries a v1 or v2 signature: a rotated release is signed v3 only"
    }
    if ($all.Schemes['v3'] -ne $true) { throw "$Apk has no v3 signature: the key rotation is missing" }
    # A v3.1 block means rotation only on Android 13+, leaving 9 to 12 on the old key.
    if ($all.Schemes['v3.1']) { throw "$Apk rotates in a v3.1 block; sign with --rotation-min-sdk-version $($script:AndroidRotationMinSdk)" }
    # apksigner verifies a v3-only APK whatever its minSdk; below 28 it would not install.
    $min = Get-AndroidApkMinSdk $Apk
    if ($min -lt $script:AndroidRotationMinSdk) { throw "$Apk has minSdkVersion $min; a v3-only APK needs $($script:AndroidRotationMinSdk)" }
    Assert-OneCert (Get-ApkSignatureReport $Apk @('--min-sdk-version', "$($script:AndroidRotationMinSdk)", '--max-sdk-version', "$($script:AndroidRotationMinSdk)")) $Pins.New "$Apk on Android 9 (v3)"
    Assert-OneCert $all $Pins.New "$Apk on current Android"
    Assert-AndroidLineage (Get-AndroidLineage $Apk) $Pins "$Apk"
    return 'rotation'
}

# Stored native libraries must sit on 16 KB page boundaries (devices with 16 KB pages map
# them in place). apksigner signs with --alignment-preserved, so this checks the layout
# Gradle produced rather than one apksigner quietly redid.
function Assert-AndroidApkAligned([string]$Apk) {
    $r = Invoke-AndroidTool $script:ZipAlign @('-c', '-P', '16', '4', $Apk)
    if ($r.Code -ne 0) { throw "$Apk is not 16 KB page aligned (zipalign -c -P 16 4):`n$($r.Lines -join "`n")" }
}

# One --ks-pass value: an env var's NAME when set (apksigner reads it there, so the
# password never sits on a command line), else the given fallback.
function Get-KsPassArg([string]$EnvName, [string]$Fallback) {
    if ([Environment]::GetEnvironmentVariable($EnvName)) { return "env:$EnvName" }
    return $Fallback
}

# Signs $InApk into $OutApk the way the pins demand and verifies the result. $OutApk is
# deleted first and only ever receives a verified APK (signed under a temporary name,
# moved once every check passed). Legacy mode signs with the old key, whose password
# defaults to the public Android debug one (`android`; that key's secrecy is the file);
# rotation signs with the release key alone (the old key signed the lineage once, at
# the ceremony, and is never needed again). The release key's password is
# only ever the SecureString the caller had typed; it sits in this process's environment
# for the apksigner call alone (apksigner reads `env:`, so it is never on a command line).
function Invoke-AndroidReleaseSign {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$InApk,
        [Parameter(Mandatory)][string]$OutApk,
        [Parameter(Mandatory)]$Pins,
        [string]$OldKeystore,
        [string]$OldKeyAlias = 'androiddebugkey',
        [string]$ReleaseKeystore,
        [string]$ReleaseKeyAlias,
        [string]$Lineage,
        [securestring]$ReleaseKsPassword,
        # The emulator upgrade proof signs a debuggable probe build with TEST keys; a
        # release never passes this.
        [switch]$AllowDebuggable
    )
    $partial = "$OutApk.partial"
    foreach ($f in @($OutApk, $partial)) {
        if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
    }
    $null = Initialize-AndroidSigningTools $Repo
    $rotate = [bool]$Pins.New
    if (-not $rotate -and ($ReleaseKeystore -or $Lineage)) {
        throw "a release key is configured but the pins have no 'new' pin: pin its certificate first (the release skill)"
    }
    if ($rotate -and -not ($ReleaseKeystore -and $ReleaseKeyAlias -and $Lineage)) {
        throw "the pins name a release key, so the release keystore, its alias and the lineage must all be configured"
    }
    if ($rotate -and -not $ReleaseKsPassword) {
        throw 'the release keystore password must be typed: run scripts/android_sign_release.ps1 in your own terminal'
    }
    if (-not $rotate -and -not $OldKeystore) { throw 'the old keystore must be configured to sign with the old key' }
    $need = if ($rotate) { @($InApk, $ReleaseKeystore, $Lineage) } else { @($InApk, $OldKeystore) }
    foreach ($f in $need) {
        if (-not (Test-Path -LiteralPath $f)) { throw "missing: $f" }
    }
    if ($rotate) { Assert-AndroidLineage (Get-AndroidLineage $Lineage) $Pins "$Lineage" }

    $common = @('sign', '--in', $InApk, '--out', $partial,
        '--v1-signing-enabled', 'false', '--v4-signing-enabled', 'false', '--alignment-preserved', 'true',
        '--debuggable-apk-permitted', $(if ($AllowDebuggable) { 'true' } else { 'false' }))
    try {
        if ($rotate) {
            $signArgs = $common + @('--v2-signing-enabled', 'false', '--v3-signing-enabled', 'true',
                '--rotation-min-sdk-version', "$($script:AndroidRotationMinSdk)", '--lineage', $Lineage,
                '--ks', $ReleaseKeystore, '--ks-key-alias', $ReleaseKeyAlias,
                '--ks-pass', 'env:HOLLOW_ANDROID_RELEASE_KS_PASS')
            try {
                $env:HOLLOW_ANDROID_RELEASE_KS_PASS = (New-Object System.Net.NetworkCredential('', $ReleaseKsPassword)).Password
                $r = Invoke-AndroidTool $script:ApkSigner $signArgs
            } finally { Remove-Item Env:HOLLOW_ANDROID_RELEASE_KS_PASS -ErrorAction SilentlyContinue }
        } else {
            $old = @('--ks', $OldKeystore, '--ks-key-alias', $OldKeyAlias,
                '--ks-pass', (Get-KsPassArg 'HOLLOW_ANDROID_OLD_KS_PASS' 'pass:android'))
            $r = Invoke-AndroidTool $script:ApkSigner ($common + @('--v2-signing-enabled', 'true', '--v3-signing-enabled', 'false') + $old)
        }
        if ($r.Code -ne 0) { throw "apksigner sign failed ($($r.Code)): $($r.Lines -join ' ')" }
        $mode = Assert-AndroidApkSignature $partial $Pins
        Assert-AndroidApkAligned $partial
        Move-Item -LiteralPath $partial -Destination $OutApk -Force
        return $mode
    } finally {
        # A refusal, a failed apksigner run or Ctrl+C: nothing unverified stays behind.
        Remove-Item -LiteralPath $partial -Force -ErrorAction SilentlyContinue
    }
}

# The old keystore release.local.env names, else the SDK's debug key under
# ANDROID_USER_HOME (which the pins then judge).
function Get-AndroidOldKeystore([hashtable]$Config) {
    $ks = $Config['ANDROID_OLD_KEYSTORE']
    if (-not $ks -and $env:ANDROID_USER_HOME) { $ks = Join-Path $env:ANDROID_USER_HOME 'debug.keystore' }
    if (-not $ks) { throw 'no ANDROID_OLD_KEYSTORE in release.local.env and no ANDROID_USER_HOME' }
    return $ks
}

function Get-AndroidOldKeyAlias([hashtable]$Config) {
    if ($Config['ANDROID_OLD_KEY_ALIAS']) { return $Config['ANDROID_OLD_KEY_ALIAS'] }
    return 'androiddebugkey'
}

# Deletes every APK step 6 can leave under this release's name (before the Gradle build,
# and again before signing). Returns @{ Signed; Unsigned }.
function Remove-AndroidReleaseOutputs([string]$OutDir, [string]$Tag) {
    $signed = Join-Path $OutDir "hollow-$Tag-android.apk"
    $unsigned = Join-Path $OutDir "hollow-$Tag-android-unsigned.apk"
    foreach ($f in @($signed, "$signed.partial", $unsigned)) {
        if (Test-Path -LiteralPath $f) { Remove-Item -LiteralPath $f -Force }
    }
    return @{ Signed = $signed; Unsigned = $unsigned }
}

# build_release.ps1 step 6 after the Gradle build. Both output names are deleted first, so
# a failed or skipped run never leaves an earlier APK under this release's name. With only
# the old pin it signs with the old key (no secret to type); with a `new` pin, or under
# -SkipSign, it leaves hollow-<tag>-android-unsigned.apk, which android_sign_release.ps1
# signs in Vitalik's terminal. Returns @{ Mode; Apk }.
function Invoke-AndroidReleaseStep {
    param(
        [Parameter(Mandatory)][string]$Repo,
        [Parameter(Mandatory)][string]$BuiltApk,
        [Parameter(Mandatory)][string]$OutDir,
        [Parameter(Mandatory)][string]$Tag,
        [Parameter(Mandatory)]$Pins,
        [Parameter(Mandatory)][hashtable]$Config,
        [switch]$SkipSign
    )
    $out = Remove-AndroidReleaseOutputs $OutDir $Tag
    $signed = $out.Signed
    $unsigned = $out.Unsigned
    if (-not (Test-Path -LiteralPath $BuiltApk)) { throw "no APK at $BuiltApk after the Gradle build" }
    if ($SkipSign -or $Pins.New) {
        Copy-Item -LiteralPath $BuiltApk -Destination $unsigned -Force
        $mode = if ($SkipSign) { 'unsigned' } else { 'awaiting-release-key' }
        return @{ Mode = $mode; Apk = $unsigned }
    }
    $mode = Invoke-AndroidReleaseSign -Repo $Repo -InApk $BuiltApk -OutApk $signed -Pins $Pins `
        -OldKeystore (Get-AndroidOldKeystore $Config) -OldKeyAlias (Get-AndroidOldKeyAlias $Config) `
        -ReleaseKeystore $Config['ANDROID_RELEASE_KEYSTORE'] -ReleaseKeyAlias $Config['ANDROID_RELEASE_KEY_ALIAS'] `
        -Lineage $Config['ANDROID_LINEAGE']
    return @{ Mode = $mode; Apk = $signed }
}
