# Self-test of the way an F-Droid APK takes from GitHub to the signature: fetch_release.ps1
# against a stand-in for gh, and what android_sign_release.ps1 asks of such a file before the
# password. Tiny APKs made here, no key, no network. macOS or Linux with the Android SDK
# (build-tools 35+, one platform), a JDK and git.
#   pwsh scripts/fdroid/fetch_release_selftest.ps1

$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
. (Join-Path $scripts 'android_signing.ps1')
Add-Type -AssemblyName System.IO.Compression.FileSystem

$script:Passed = 0
$script:Failed = @()
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:Passed++; Write-Host "PASS $name" -ForegroundColor Green }
    else { $script:Failed += $name; Write-Host "FAIL $name $detail" -ForegroundColor Red }
}

$null = Initialize-AndroidSigningTools (Split-Path $scripts -Parent)
$platform = @(Get-ChildItem -LiteralPath (Join-Path (Get-AndroidSdkDir $scripts) 'platforms') -Directory |
        Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'android.jar') } | Sort-Object Name -Descending)[0]
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ('hollow-fdroid-fetch-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tmp | Out-Null
$savedPath = $env:PATH
try {
    function T([string]$name) { return (Join-Path $tmp $name) }
    $digits = [ordered]@{ 'armeabi-v7a' = 1; 'arm64-v8a' = 2; 'x86_64' = 4 }
    $sides = @('a', 'b', 'c', 'fdroidserver')

    $script:made = 0
    function New-Apk([string]$abi, [hashtable]$other = @{}) {
        $v = @{ Package = 'com.anonlisten.hollow'; Name = '9.8.7'; Code = 650 + $digits[$abi]; Abis = @($abi) }
        foreach ($k in $other.Keys) { $v[$k] = $other[$k] }
        $script:made++
        $dir = T "apk-$script:made"
        New-Item -ItemType Directory $dir | Out-Null
        [System.IO.File]::WriteAllText((Join-Path $dir 'AndroidManifest.xml'), '<?xml version="1.0" encoding="utf-8"?>' +
            "<manifest xmlns:android=`"http://schemas.android.com/apk/res/android`" package=`"$($v.Package)`" android:versionCode=`"$($v.Code)`" android:versionName=`"$($v.Name)`">" +
            '<uses-sdk android:minSdkVersion="28" android:targetSdkVersion="36"/><application android:hasCode="false"/></manifest>')
        $apk = Join-Path $dir 'out.apk'
        $r = Invoke-AndroidTool $script:Aapt2 @('link', '-o', $apk, '--manifest', (Join-Path $dir 'AndroidManifest.xml'), '-I', (Join-Path $platform.FullName 'android.jar'))
        if ($r.Code -ne 0) { throw "aapt2 link failed: $($r.Lines -join ' ')" }
        $zip = [System.IO.Compression.ZipFile]::Open($apk, 'Update')
        foreach ($a in $v.Abis) { $s = $zip.CreateEntry("lib/$a/libprobe.so").Open(); $s.WriteByte(7); $s.Dispose() }
        $zip.Dispose()
        return $apk
    }
    function Git([string[]]$a) {
        $r = Invoke-AndroidTool (Get-GitExe) (@('-C', $co, '-c', 'user.name=selftest', '-c', 'user.email=selftest@invalid', '-c', 'commit.gpgsign=false') + $a)
        if ($r.Code -ne 0) { throw "git $($a -join ' ') failed: $($r.Lines -join ' ')" }
        return $r.Lines
    }
    $co = T 'checkout'
    New-Item -ItemType Directory -Force (Join-Path $co 'android') | Out-Null
    [System.IO.File]::WriteAllText((Join-Path $co 'pubspec.yaml'), "name: hollow`nversion: 9.8.7+65`n")
    [System.IO.File]::WriteAllText((Join-Path $co 'android/signing_pins.txt'), "old $('a' * 64)`nnew $('b' * 64)`n")
    $null = Git @('init', '-q'); $null = Git @('add', '.'); $null = Git @('commit', '-q', '-m', 'release')
    $commit = @(Git @('rev-parse', 'HEAD'))[0]
    [System.IO.File]::WriteAllText((Join-Path $co 'notes.txt'), 'untracked, in no build')

    # gh, as far as fetch_release.ps1 uses it: answers from the folder of the case, logs its calls.
    New-Item -ItemType Directory (T 'bin') | Out-Null
    [System.IO.File]::WriteAllText((T 'bin/gh'), @'
#!/usr/bin/env bash
echo "$*" >> "$CASE/log"
case "$1 $2" in
  'api repos/'*) cat "$CASE/run.json" ;;
  'run download') while [ "$1" != -D ]; do shift; done; cp -R "$CASE/artifacts/." "$2" ;;
  'attestation verify') [ ! -e "$CASE/unattested" ] || { echo 'no attestation' >&2; exit 1; } ;;
  *) exit 9 ;;
esac
'@)
    & chmod +x (T 'bin/gh')
    $env:PATH = "$(T 'bin'):$savedPath"

    $good = @{}
    foreach ($abi in $digits.Keys) { $good[$abi] = New-Apk $abi }
    $hostExe = (Get-Process -Id $PID).Path
    function Run-Script([string]$script, [string[]]$a) {
        $ErrorActionPreference = 'Continue'
        $o = @('' | & $hostExe -NoProfile -NonInteractive -File (Join-Path $scripts $script) @a -Repo $co 2>&1 | ForEach-Object { "$_" })
        # PowerShell wraps an error to the console's width; the checks read it as one line.
        $text = (($o -join "`n") -replace "\e\[[0-9;]*m", '') -replace '\s*\n\s*\|?\s*', ' '
        return @{ Code = $LASTEXITCODE; Text = $text }
    }

    # One fetch: `Change` edits the folder of the case ($d) or the run's answer ($j) first.
    $script:case = 0
    function Fetch([scriptblock]$Change = {}, [string[]]$More = @()) {
        $script:case++
        $d = T "case-$script:case"
        foreach ($abi in $digits.Keys) {
            foreach ($s in $sides) {
                New-Item -ItemType Directory -Force "$d/artifacts/apk-$abi-$s" | Out-Null
                Copy-Item $good[$abi] "$d/artifacts/apk-$abi-$s/x.apk"
                [System.IO.File]::WriteAllText("$d/artifacts/apk-$abi-$s/x.txt", "built`ncommit $commit`ncommit time 1`n")
            }
        }
        $j = @{ path = '.github/workflows/fdroid.yml'; status = 'completed'; conclusion = 'success'; head_sha = $commit
            repository = @{ full_name = 'VitalikPro13/HOLLOW' }; head_repository = @{ full_name = 'VitalikPro13/HOLLOW' } }
        . $Change
        [System.IO.File]::WriteAllText("$d/run.json", ($j | ConvertTo-Json))
        $env:CASE = $d
        $r = Run-Script 'fdroid/fetch_release.ps1' (@('4711', "$d/out") + $More)
        $r.Out = "$d/out"
        $r.Left = @(Get-ChildItem -LiteralPath "$d/out" -ErrorAction SilentlyContinue | ForEach-Object { $_.Name } | Sort-Object)
        $r.Log = if (Test-Path "$d/log") { @(Get-Content "$d/log") } else { @() }
        return $r
    }
    # Every build of an ABI replaced by the same other APK: only its contents give it away.
    function All([string]$d, [string]$abi, [string]$apk) { foreach ($s in $sides) { Copy-Item $apk "$d/artifacts/apk-$abi-$s/x.apk" -Force } }
    function Refused([string]$name, $r, [string]$why) {
        Check $name ($r.Code -ne 0 -and $r.Text -match $why -and $r.Left.Count -eq 0 -and $r.Text -notmatch 'android_sign_release\.ps1 ''') "$($r.Text) [$($r.Left)]"
    }

    # --- what passes ---
    $ok = Fetch
    $names = @($digits.Keys | ForEach-Object { "hollow-9.8.7-fdroid-$_-android-unsigned.apk" } | Sort-Object)
    Check 'a green run of this commit leaves the three APKs and nothing else' (
        $ok.Code -eq 0 -and ($ok.Left -join ' ') -ceq ($names -join ' ')) "$($ok.Text) [$($ok.Left)]"
    $commands = @([regex]::Matches($ok.Text, "android_sign_release\.ps1 '([^']+)' -Sha256 ([0-9a-f]{64})") | ForEach-Object { @{ Apk = $_.Groups[1].Value; Sha = $_.Groups[2].Value } })
    Check 'it prints one signing command per APK, with the hash of the file' (
        $commands.Count -eq 3 -and @($commands | Where-Object { (Get-FileHash $_.Apk).Hash.ToLower() -cne $_.Sha }).Count -eq 0) $ok.Text
    $verified = @($ok.Log | Where-Object { $_ -match '^attestation verify ' })
    Check 'each APK is attested by fdroid.yml of HOLLOW, on this commit, on a GitHub machine' (
        $verified.Count -eq 3 -and @($verified | Where-Object {
                $_ -cnotlike "*-R VitalikPro13/HOLLOW --signer-workflow VitalikPro13/HOLLOW/.github/workflows/fdroid.yml --source-digest $commit --deny-self-hosted-runners" }).Count -eq 0) ($verified -join '; ')

    # --- the run ---
    Refused 'a red run is refused' (Fetch { $j.conclusion = 'failure' }) 'only a green run'
    Refused 'a run that has not ended is refused' (Fetch { $j.status = 'in_progress' }) 'only a green run'
    Refused 'a run on another commit is refused' (Fetch { $j.head_sha = 'c' * 40 }) 'this checkout stands on'
    Refused 'a run of another workflow is refused' (Fetch { $j.path = '.github/workflows/ci.yml' }) 'not of \.github/workflows/fdroid\.yml'
    Refused "a run on a fork's code is refused" (Fetch { $j.head_repository = @{ full_name = 'someone/HOLLOW' } }) 'the code of someone/HOLLOW'
    Refused 'an answer about another repository is refused' (Fetch { $j.repository = @{ full_name = 'someone/HOLLOW' } }) 'not of VitalikPro13/HOLLOW'
    Refused 'APKs without an attestation are refused' (Fetch { New-Item "$d/unattested" | Out-Null }) 'attestation verify .* failed'

    # --- this machine ---
    [System.IO.File]::AppendAllText((Join-Path $co 'pubspec.yaml'), "# edited`n")
    Refused 'a checkout with a changed file is refused' (Fetch) 'uncommitted changes'
    [System.IO.File]::WriteAllText((Join-Path $co 'pubspec.yaml'), "name: hollow`nversion: 9.8.7+65`n")
    $r = Fetch { New-Item -ItemType Directory "$d/out" | Out-Null; [System.IO.File]::WriteAllText("$d/out/old.apk", 'OLD') }
    Check 'a folder with an older download is refused and left alone' ($r.Code -ne 0 -and $r.Text -match 'not empty' -and ($r.Left -join ' ') -ceq 'old.apk') $r.Text

    # --- the builds ---
    foreach ($s in $sides) {
        Refused "build $s differing from the others is refused" (Fetch { [System.IO.File]::AppendAllText("$d/artifacts/apk-x86_64-$s/x.apk", '.') }) 'the builds of x86_64 differ'
        Refused "a run without build $s is refused" (Fetch { Remove-Item -Recurse "$d/artifacts/apk-arm64-v8a-$s" }) 'holds the builds'
    }
    Refused 'a run without one of the ABIs is refused' (Fetch { foreach ($s in $sides) { Remove-Item -Recurse "$d/artifacts/apk-x86_64-$s" } }) 'holds the builds'
    Refused 'a build with two APKs is refused' (Fetch { Copy-Item $good['x86_64'] "$d/artifacts/apk-x86_64-a/y.apk" }) 'holds 2 APKs'
    $wrong = [ordered]@{
        'package' = New-Apk 'x86_64' @{ Package = 'com.anonlisten.other' }
        'version name' = New-Apk 'x86_64' @{ Name = '9.8.6' }
        'version code' = New-Apk 'x86_64' @{ Code = 65 }
        'ABI' = New-Apk 'x86_64' @{ Abis = @('arm64-v8a') }
        # A name that sorts after the right one: aapt2 lists them by name.
        'second ABI' = New-Apk 'x86_64' @{ Abis = @('x86_64', 'zz') }
    }
    foreach ($what in $wrong.Keys) {
        Refused "four equal builds with the wrong $what are refused" (Fetch { All $d 'x86_64' $wrong[$what] }) "this commit's is"
    }

    # --- a tag built with a recipe fixed since ---
    Refused 'builds of another source than this commit are refused' (Fetch {
            [System.IO.File]::WriteAllText("$d/artifacts/apk-x86_64-c/x.txt", "commit $('e' * 40)`n") }) 'expected the source'
    Refused 'a build that does not name its source is refused' (Fetch {
            [System.IO.File]::WriteAllText("$d/artifacts/apk-x86_64-c/x.txt", "commit time 1`n") }) 'expected the source'
    $released = $commit
    $null = Git @('tag', 'v9.8.7-beta')
    [System.IO.File]::WriteAllText((Join-Path $co 'recipe.yml'), 'fixed')
    $null = Git @('add', 'recipe.yml'); $null = Git @('commit', '-q', '-m', 'recipe')
    $commit = @(Git @('rev-parse', 'HEAD'))[0]
    function Of([string]$d, [string]$source) {
        foreach ($abi in $digits.Keys) { foreach ($s in $sides) { [System.IO.File]::WriteAllText("$d/artifacts/apk-$abi-$s/x.txt", "commit $source`n") } }
    }
    $r = Fetch { Of $d $released } @('-Tag', 'v9.8.7-beta')
    Check 'a run on this commit that built the tag passes, attested for this commit' ($r.Code -eq 0 -and
        ($r.Left -join ' ') -ceq ($names -join ' ') -and $r.Text -match "source v9\.8\.7-beta $released" -and
        @($r.Log | Where-Object { $_ -clike "attestation verify *--source-digest $commit *" }).Count -eq 3) "$($r.Text) [$($r.Left)]"
    Refused 'builds of the tag are refused when no tag was named' (Fetch { Of $d $released }) 'expected the source'
    Refused 'builds of this commit are refused when a tag was named' (Fetch {} @('-Tag', 'v9.8.7-beta')) 'expected the source'
    Refused 'one build of this commit among those of the tag is refused' (Fetch {
            Of $d $released; [System.IO.File]::WriteAllText("$d/artifacts/apk-x86_64-fdroidserver/x.txt", "commit $commit`n") } @('-Tag', 'v9.8.7-beta')) 'expected the source'
    Refused 'a run on the tag itself is refused when this checkout is later' (Fetch { Of $d $released; $j.head_sha = $released } @('-Tag', 'v9.8.7-beta')) 'this checkout stands on'
    Refused 'a tag this checkout does not know is refused' (Fetch { Of $d $released } @('-Tag', 'v9.8.5-beta')) 'has no tag'
    [System.IO.File]::WriteAllText((Join-Path $co 'pubspec.yaml'), "name: hollow`nversion: 9.8.8+66`n")
    $null = Git @('commit', '-q', '-a', '-m', 'bump')
    $commit = @(Git @('rev-parse', 'HEAD'))[0]
    Refused 'a tag of another version than this checkout is refused' (Fetch { Of $d $released } @('-Tag', 'v9.8.7-beta')) 'this checkout is 9\.8\.8'
    $null = Git @('reset', '-q', '--hard', $released)
    $commit = $released

    # --- a rehearsal never looks like a release ---
    $r = Fetch {
        $j.head_sha = 'c' * 40; $j.repository = $j.head_repository = @{ full_name = 'VitalikPro13/hollow-testing' }
        foreach ($s in $sides) { foreach ($a in 'x86_64', 'armeabi-v7a') { Remove-Item -Recurse "$d/artifacts/apk-$a-$s" } }
    } @('-TestRepo', 'VitalikPro13/hollow-testing')
    Check 'a rehearsal says so, prints no signing command and names its files TEST-' ($r.Code -eq 0 -and
        ($r.Left -join ' ') -ceq 'TEST-hollow-9.8.7-fdroid-arm64-v8a-android-unsigned.apk' -and
        [regex]::Matches($r.Text, 'NOT FOR A RELEASE').Count -eq 2 -and $r.Text -notmatch 'android_sign_release') "$($r.Text) [$($r.Left)]"
    $test = Join-Path $r.Out $r.Left[0]
    $r = Run-Script 'android_sign_release.ps1' @($test, '-Sha256', (Get-FileHash $test).Hash)
    Check 'the signing command refuses the file of a rehearsal' ($r.Code -ne 0 -and $r.Text -match 'expected the unsigned APK') $r.Text

    # --- the signing command, before any password ---
    $signed = 'run this in your own terminal' # It got past every check of the file.
    foreach ($c in $commands) {
        $r = Run-Script 'android_sign_release.ps1' @($c.Apk, '-Sha256', $c.Sha)
        Check "the printed command gets as far as the password for $(Split-Path $c.Apk -Leaf)" ($r.Text -match $signed -and $r.Text -match "$($c.Sha)" -and $r.Text -match 'com\.anonlisten\.hollow 9\.8\.7 code 65[124] ') $r.Text
    }
    $arm = $commands | Where-Object { $_.Apk -match 'arm64' }
    $r = Run-Script 'android_sign_release.ps1' @($arm.Apk)
    Check 'an F-Droid APK without -Sha256 is refused' ($r.Code -ne 0 -and $r.Text -match 'needs -Sha256') $r.Text
    $r = Run-Script 'android_sign_release.ps1' @($arm.Apk, '-Sha256', ('0' * 64))
    Check 'an F-Droid APK with another hash is refused' ($r.Code -ne 0 -and $r.Text -match 'has the SHA-256') $r.Text
    New-Item -ItemType Directory (T 'sign') | Out-Null
    function Sign-As([string]$leaf, [string]$apk, [bool]$hash = $true) {
        $p = T "sign/$leaf"
        Copy-Item $apk $p -Force
        return (Run-Script 'android_sign_release.ps1' (@($p) + $(if ($hash) { @('-Sha256', (Get-FileHash $p).Hash) } else { @() })))
    }
    foreach ($what in $wrong.Keys) {
        $r = Sign-As 'hollow-9.8.7-fdroid-x86_64-android-unsigned.apk' $wrong[$what]
        Check "an F-Droid APK with the wrong $what is refused, whatever its hash" ($r.Code -ne 0 -and $r.Text -match "this commit's is") $r.Text
    }
    $r = Sign-As 'hollow-9.8.6-fdroid-x86_64-android-unsigned.apk' $good['x86_64']
    Check 'a file name with another version is refused' ($r.Code -ne 0 -and $r.Text -match 'does not name the version') $r.Text
    $r = Sign-As 'hollow-9.8.7-fdroid-mips-android-unsigned.apk' $good['x86_64']
    Check 'a file name with an unknown ABI is refused' ($r.Code -ne 0 -and $r.Text -match 'fdroid-<abi>') $r.Text
    $r = Sign-As 'hollow-9.8.7-FDROID-x86_64-android-unsigned.apk' $good['x86_64'] $false
    Check 'capitals in the name are no way around the hash' ($r.Code -ne 0 -and $r.Text -match 'needs -Sha256') $r.Text
    foreach ($code in 65, 654, 640) {
        $r = Sign-As 'hollow-9.8.7-android-unsigned.apk' (New-Apk 'x86_64' @{ Code = $code; Abis = @($digits.Keys) }) $false
        Check "the website's APK with the version code $code instead of 650 is refused" ($r.Code -ne 0 -and $r.Text -match 'makes it 650') $r.Text
    }
    $r = Sign-As 'hollow-9.8.7-android-unsigned.apk' (New-Apk 'x86_64' @{ Code = 650; Abis = @($digits.Keys) }) $false
    Check "the website's APK needs no hash" ($r.Text -match $signed) $r.Text
    $web = T 'sign/hollow-9.8.7-android-unsigned.apk'
    $r = Run-Script 'android_sign_release.ps1' @($web, '-Sha256', ('0' * 64))
    Check 'a hash given for it counts all the same' ($r.Code -ne 0 -and $r.Text -match 'has the SHA-256') $r.Text
} finally {
    $env:PATH = $savedPath
    Remove-Item Env:CASE -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
if ($script:Failed.Count -gt 0) {
    Write-Host "$($script:Passed) passed, $($script:Failed.Count) FAILED: $($script:Failed -join '; ')" -ForegroundColor Red
    exit 1
}
Write-Host "all $($script:Passed) checks passed" -ForegroundColor Green
