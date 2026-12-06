# Self-test for release_pins_guard.ps1: a Release folder passes only with the pinned
# ffmpeg.exe, libcrypto-3-x64.dll and mdk DLLs (unsigned or signed by sign_release.ps1),
# and a leftover libssl-3-x64.dll or stale mdk/ffmpeg-N DLL is removed. Where Python is
# installed, release_provenance.py's PE digest must agree with the guard's.
#   pwsh scripts/release_pins_guard_selftest.ps1                 # macOS, Linux
#   powershell -File scripts\release_pins_guard_selftest.ps1     # Windows
# Windows PowerShell 5.1: no pwsh-only syntax.

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'release_pins_guard.ps1')

$script:Passed = 0
$script:Failed = @()
function Check([string]$name, [bool]$ok, [string]$detail = '') {
    if ($ok) { $script:Passed++; Write-Host "PASS $name" -ForegroundColor Green }
    else { $script:Failed += $name; Write-Host "FAIL $name $detail" -ForegroundColor Red }
}

# A minimal PE32+ image carrying $Body padded to $Len bytes; -Signed pads the file to 8
# bytes with zeros and appends a certificate table the way signtool does, and sets a checksum.
function New-FakePe([string]$Body, [switch]$Signed, [int]$Checksum = 0, [int]$Len = 64) {
    $b = New-Object byte[] 0x200
    $b[0] = 0x4D; $b[1] = 0x5A
    [BitConverter]::GetBytes([int]0x80).CopyTo($b, 0x3C)
    [BitConverter]::GetBytes([uint32]0x00004550).CopyTo($b, 0x80)
    $opt = 0x80 + 24
    [BitConverter]::GetBytes([uint16]0x20B).CopyTo($b, $opt)
    [BitConverter]::GetBytes([uint32]$Checksum).CopyTo($b, $opt + 64)
    $all = [byte[]]($b + [System.Text.Encoding]::UTF8.GetBytes($Body.PadRight($Len, '.')))
    if ($Signed) {
        $pad = (8 - ($all.Length % 8)) % 8
        if ($pad) { $all = [byte[]]($all + (New-Object byte[] $pad)) }
        $cert = [System.Text.Encoding]::UTF8.GetBytes('PKCS7'.PadRight(40, '#'))
        $certDir = $opt + 112 + 32
        [BitConverter]::GetBytes([uint32]$all.Length).CopyTo($all, $certDir)
        [BitConverter]::GetBytes([uint32]$cert.Length).CopyTo($all, $certDir + 4)
        [BitConverter]::GetBytes([uint32]0x1234).CopyTo($all, $opt + 64)
        $all = [byte[]]($all + $cert)
    }
    return , $all
}

function Sha([byte[]]$bytes) { Get-Sha256Hex $bytes }

# A fake repo (pins + vendor ffmpeg), fake OpenSSL and mdk SDK bin folders and a Release folder.
function New-Case([hashtable]$release, [string[]]$ffPins, [string[]]$osPins, [string[]]$mdkPins = $script:MdkPins, [hashtable]$mdkSdk = $script:MdkSdk) {
    $root = Join-Path ([System.IO.Path]::GetTempPath()) ("hollow-pins-guard-" + [guid]::NewGuid().ToString('N'))
    $c = @{ root = $root; repo = (Join-Path $root 'repo'); rel = (Join-Path $root 'Release'); bin = (Join-Path $root 'openssl'); mdk = (Join-Path $root 'mdk-sdk') }
    foreach ($d in (Join-Path $c.repo 'third_party/ffmpeg'), (Join-Path $c.repo 'third_party/openssl'), (Join-Path $c.repo 'third_party/mdk'), (Join-Path $c.repo 'vendor/ffmpeg'), $c.rel, $c.bin, $c.mdk) {
        New-Item -ItemType Directory -Force $d | Out-Null
    }
    [System.IO.File]::WriteAllLines((Join-Path $c.repo 'third_party/ffmpeg/ffmpeg_pins.txt'), [string[]](@('# comment') + $ffPins))
    [System.IO.File]::WriteAllLines((Join-Path $c.repo 'third_party/openssl/openssl_win64_pin.txt'), [string[]](@('# comment') + $osPins))
    [System.IO.File]::WriteAllLines((Join-Path $c.repo 'third_party/mdk/mdk_windows_x64_dlls.txt'), [string[]](@('# comment') + $mdkPins))
    [System.IO.File]::WriteAllText((Join-Path $c.repo 'third_party/mdk/mdk_pin.cmake'), $script:MdkCmake)
    [System.IO.File]::WriteAllBytes((Join-Path $c.repo 'vendor/ffmpeg/ffmpeg-win-x64.exe'), $script:FfSrc)
    [System.IO.File]::WriteAllBytes((Join-Path $c.bin 'libcrypto-3-x64.dll'), $script:OsSrc)
    foreach ($k in $mdkSdk.Keys) { [System.IO.File]::WriteAllBytes((Join-Path $c.mdk $k), $mdkSdk[$k]) }
    foreach ($k in $release.Keys) { [System.IO.File]::WriteAllBytes((Join-Path $c.rel $k), $release[$k]) }
    return $c
}

function Refusal($c) {
    try { Assert-ReleasePins $c.rel $c.repo $c.bin $c.mdk | Out-Null; return '' } catch { return "$($_.Exception.Message)" }
}

$script:FfSrc = New-FakePe 'ffmpeg n7.1'
$script:OsSrc = New-FakePe 'libcrypto 3.6.1'
# mdk.dll is not 8-byte aligned, so its signed copy carries signtool's zero padding.
$mdkSrc = New-FakePe 'mdk 0.40.1' -Len 61
$mdkFf = New-FakePe 'mdk ffmpeg-9'
$script:MdkSdk = @{ 'mdk.dll' = $mdkSrc; 'ffmpeg-9.dll' = $mdkFf }
$archSha = 'a' * 64
$script:MdkCmake = "set(HOLLOW_MDK_VERSION `"0.40.1`")`nif(WIN32)`n  set(_hollow_mdk_asset `"x.7z`")`n  set(_hollow_mdk_file `"y.7z`")`n  set(_hollow_mdk_sha256 `"$archSha`")`nelseif(LINUX)`n  set(_hollow_mdk_sha256 `"$('b' * 64)`")`nendif()`n"
$script:MdkPins = @("archive 0.40.1 $archSha", "mdk.dll $(Sha $mdkSrc)", "ffmpeg-9.dll $(Sha $mdkFf)")
$ffPin = "win-x64 $(Sha $script:FfSrc) https://example.invalid/ffmpeg-win-x64.exe"
$osPin = "3.6.1 $(Sha $script:OsSrc)"
$unsigned = @{ 'ffmpeg.exe' = $script:FfSrc; 'libcrypto-3-x64.dll' = $script:OsSrc; 'mdk.dll' = $mdkSrc; 'ffmpeg-9.dll' = $mdkFf }
$signed = @{ 'ffmpeg.exe' = (New-FakePe 'ffmpeg n7.1' -Signed); 'libcrypto-3-x64.dll' = (New-FakePe 'libcrypto 3.6.1' -Signed)
    'mdk.dll' = (New-FakePe 'mdk 0.40.1' -Len 61 -Signed); 'ffmpeg-9.dll' = (New-FakePe 'mdk ffmpeg-9' -Signed) }
Check 'a signed unaligned file carries padding' (($signed['mdk.dll'].Length - 40) % 8 -eq 0 -and $mdkSrc.Length % 8 -ne 0)

$c = New-Case $unsigned @($ffPin) @($osPin)
Check 'the pinned pair passes unsigned' ((Refusal $c) -eq '') (Refusal $c)
Remove-Item -LiteralPath $c.root -Recurse -Force

$c = New-Case $signed @($ffPin) @($osPin)
Check 'the pinned pair passes once signed' ((Refusal $c) -eq '') (Refusal $c)
Remove-Item -LiteralPath $c.root -Recurse -Force

$withStale = $unsigned.Clone()
foreach ($n in 'libssl-3-x64.dll', 'ffmpeg-8.dll', 'mdk-old.dll', 'other.dll') { $withStale[$n] = (New-FakePe $n) }
$c = New-Case $withStale @($ffPin) @($osPin)
$why = Refusal $c
[string[]]$left = @(Get-ChildItem -LiteralPath $c.rel -File | ForEach-Object { $_.Name })
[Array]::Sort($left, [StringComparer]::Ordinal)
Check 'leftover libssl and stale mdk/ffmpeg-N DLLs are removed, the folder passes' ($why -eq '' -and ($left -join ',') -eq 'ffmpeg-9.dll,ffmpeg.exe,libcrypto-3-x64.dll,mdk.dll,other.dll') "$why $($left -join ',')"
Remove-Item -LiteralPath $c.root -Recurse -Force

function Without([hashtable]$h, [string]$k) { $x = $h.Clone(); $x.Remove($k); return $x }
function With([hashtable]$h, [string]$k, $v) { $x = $h.Clone(); $x[$k] = $v; return $x }
$noFf = Without $unsigned 'ffmpeg.exe'
$otherFf = With $unsigned 'ffmpeg.exe' (New-FakePe 'gyan essentials')
$otherFfSigned = With $unsigned 'ffmpeg.exe' (New-FakePe 'gyan essentials' -Signed)
$noOs = Without $unsigned 'libcrypto-3-x64.dll'
$otherOs = With $unsigned 'libcrypto-3-x64.dll' (New-FakePe 'libcrypto 3.6.0' -Signed)
$otherMdk = With $unsigned 'mdk.dll' (New-FakePe 'mdk 0.39.1' -Len 61 -Signed)
$noMdkFf = Without $unsigned 'ffmpeg-9.dll'
$cases = @(
    @{ name = 'a missing ffmpeg'; rel = $noFf; ff = @($ffPin); os = @($osPin); expect = 'has no ffmpeg.exe' },
    @{ name = 'another ffmpeg'; rel = $otherFf; ff = @($ffPin); os = @($osPin); expect = 'is not the pinned ffmpeg' },
    @{ name = 'another ffmpeg, signed'; rel = $otherFfSigned; ff = @($ffPin); os = @($osPin); expect = 'is not the pinned ffmpeg' },
    @{ name = 'a missing libcrypto'; rel = $noOs; ff = @($ffPin); os = @($osPin); expect = 'has no libcrypto-3-x64.dll' },
    @{ name = 'another libcrypto'; rel = $otherOs; ff = @($ffPin); os = @($osPin); expect = 'is not the pinned OpenSSL 3.6.1' },
    @{ name = 'a vendor ffmpeg off its pin'; rel = $unsigned; ff = @("win-x64 $('0' * 64) https://example.invalid/f.exe"); os = @($osPin); expect = 'not the pinned' },
    @{ name = 'an OpenSSL install off its pin'; rel = $unsigned; ff = @($ffPin); os = @("3.6.1 $('0' * 64)"); expect = 'not the pinned' },
    @{ name = 'two win-x64 pins'; rel = $unsigned; ff = @($ffPin, $ffPin); os = @($osPin); expect = 'exactly one win-x64' },
    @{ name = 'a pin with no digest'; rel = $unsigned; ff = @('win-x64 https://example.invalid/f.exe'); os = @($osPin); expect = 'exactly one win-x64' },
    @{ name = 'an http pin'; rel = $unsigned; ff = @("win-x64 $(Sha $script:FfSrc) http://example.invalid/f.exe"); os = @($osPin); expect = 'exactly one win-x64' },
    @{ name = 'no OpenSSL pin'; rel = $unsigned; ff = @($ffPin); os = @(); expect = "exactly one '<version> <sha256>'" },
    @{ name = 'another mdk.dll, signed'; rel = $otherMdk; ff = @($ffPin); os = @($osPin); expect = 'is not the pinned mdk 0.40.1 mdk.dll' },
    @{ name = "a missing mdk ffmpeg-9.dll"; rel = $noMdkFf; ff = @($ffPin); os = @($osPin); expect = 'has no ffmpeg-9.dll' },
    @{ name = 'an mdk SDK copy off its pin'; rel = $unsigned; ff = @($ffPin); os = @($osPin); sdk = (With $script:MdkSdk 'mdk.dll' (New-FakePe 'mdk tampered' -Len 61)); expect = 'not the pinned' },
    @{ name = 'mdk DLL pins of another archive'; rel = $unsigned; ff = @($ffPin); os = @($osPin); mdk = (@("archive 0.40.1 $('c' * 64)") + $script:MdkPins[1..2]); expect = 'mdk_pin.cmake' },
    @{ name = 'mdk DLL pins of another version'; rel = $unsigned; ff = @($ffPin); os = @($osPin); mdk = (@("archive 0.39.1 $archSha") + $script:MdkPins[1..2]); expect = 'mdk_pin.cmake' },
    @{ name = 'an mdk DLL pinned twice'; rel = $unsigned; ff = @($ffPin); os = @($osPin); mdk = ($script:MdkPins + $script:MdkPins[1]); expect = 'pinned twice' },
    @{ name = 'no mdk.dll pin'; rel = $unsigned; ff = @($ffPin); os = @($osPin); mdk = @($script:MdkPins[0], $script:MdkPins[2]); expect = 'pins no mdk.dll' }
)
foreach ($k in $cases) {
    $mp = if ($k.ContainsKey('mdk')) { [string[]]$k.mdk } else { $script:MdkPins }
    $sdk = if ($k.ContainsKey('sdk')) { $k.sdk } else { $script:MdkSdk }
    $c = New-Case $k.rel $k.ff $k.os $mp $sdk
    $why = Refusal $c
    Check "refuses $($k.name)" ($why -ne '' -and $why.Contains($k.expect)) $why
    Remove-Item -LiteralPath $c.root -Recurse -Force
}

# The share audio capturer (#185): the Release copy is the repo's build, and that build
# is newer than every source it is made from.
# A capturer tree shaped like the real one: CMakeLists.txt with common, WIN32 and UNIX
# source lists, a header chain, and Linux-only sources the Windows build never compiles.
function New-CapturerCase($built, $release, [string]$Stale = '') {
    $root = Join-Path ([System.IO.Path]::GetTempPath()) ("hollow-capturer-guard-" + [guid]::NewGuid().ToString('N'))
    $app = Join-Path $root 'repo/packages/flutter_webrtc/test_apps/screen_audio_test'
    $win = Join-Path $root 'repo/packages/flutter_webrtc/windows'
    $rel = Join-Path $root 'Release'
    foreach ($d in (Join-Path $app 'build/Release'), $win, $rel) { New-Item -ItemType Directory -Force $d | Out-Null }
    $cmake = "set(COMMON_SOURCES`n  main.cpp`n)`nif(WIN32)`n  list(APPEND COMMON_SOURCES`n    share_audio_pick.cc`n    ../../windows/wasapi_loopback_capturer.cc`n  )`nelseif(UNIX)`n  list(APPEND COMMON_SOURCES`n    pulse_sink_input_capturer.cc`n  )`nendif()`n"
    $files = @{
        'CMakeLists.txt' = $cmake
        'main.cpp' = "#ifdef _WIN32`n#include <windows.h>`n#include `"win_only.h`"`n#else`n#include `"posix_only.h`"`n#ifdef __linux__`n#include `"pulse_sink_input_capturer.h`"`n#endif`n#endif`n#include `"share_audio_pick.h`"`n"
        'win_only.h' = "// win`n"
        'posix_only.h' = "// posix`n"
        'share_audio_pick.cc' = "#include `"share_audio_pick.h`"`n"
        'share_audio_pick.h' = "#include `"pick_detail.h`"`n"
        'pick_detail.h' = "// leaf`n"
        'pulse_sink_input_capturer.cc' = "#include `"pulse_sink_input_capturer.h`"`n"
        'pulse_sink_input_capturer.h' = "// linux`n"
        'README.md' = "readme`n"
    }
    foreach ($n in $files.Keys) { [System.IO.File]::WriteAllText((Join-Path $app $n), $files[$n]) }
    [System.IO.File]::WriteAllText((Join-Path $win 'wasapi_loopback_capturer.cc'), "#include `"wasapi_loopback_capturer.h`"`n")
    [System.IO.File]::WriteAllText((Join-Path $win 'wasapi_loopback_capturer.h'), "// win`n")
    $old = (Get-Date).ToUniversalTime().AddMinutes(-10)
    Get-ChildItem -LiteralPath $app, $win -File | ForEach-Object { $_.LastWriteTimeUtc = $old }
    if ($built) { [System.IO.File]::WriteAllBytes((Join-Path $app 'build/Release/screen_audio_test.exe'), [byte[]]$built) }
    if ($release) { [System.IO.File]::WriteAllBytes((Join-Path $rel 'screen_audio_capturer.exe'), [byte[]]$release) }
    if ($Stale) { (Get-Item -LiteralPath (Join-Path $app $Stale)).LastWriteTimeUtc = (Get-Date).ToUniversalTime().AddMinutes(5) }
    return @{ root = $root; repo = (Join-Path $root 'repo'); rel = $rel }
}
function CapturerRefusal($c) {
    try { Assert-CapturerCurrent $c.rel $c.repo | Out-Null; return '' } catch { return "$($_.Exception.Message)" }
}
$capBuilt = New-FakePe 'screen_audio_test 185'
$capCases = @(
    @{ name = 'the current capturer passes unsigned'; built = $capBuilt; rel = $capBuilt; expect = '' },
    @{ name = 'the current capturer passes once signed'; built = $capBuilt; rel = (New-FakePe 'screen_audio_test 185' -Signed); expect = '' },
    @{ name = 'refuses a capturer build older than a source'; built = $capBuilt; rel = $capBuilt; stale = '../../windows/wasapi_loopback_capturer.cc'; expect = 'is older than wasapi_loopback_capturer.cc' },
    @{ name = 'refuses a capturer build older than a header a source includes'; built = $capBuilt; rel = $capBuilt; stale = 'pick_detail.h'; expect = 'is older than pick_detail.h' },
    @{ name = 'refuses a capturer build older than a header of the windows dir'; built = $capBuilt; rel = $capBuilt; stale = '../../windows/wasapi_loopback_capturer.h'; expect = 'is older than wasapi_loopback_capturer.h' },
    @{ name = 'refuses a capturer build older than CMakeLists.txt'; built = $capBuilt; rel = $capBuilt; stale = 'CMakeLists.txt'; expect = 'is older than CMakeLists.txt' },
    @{ name = 'a newer Linux-only source leaves the Windows build current'; built = $capBuilt; rel = $capBuilt; stale = 'pulse_sink_input_capturer.cc'; expect = '' },
    @{ name = 'a newer Linux-only header leaves the Windows build current'; built = $capBuilt; rel = $capBuilt; stale = 'pulse_sink_input_capturer.h'; expect = '' },
    @{ name = 'refuses a capturer build older than a header included under _WIN32'; built = $capBuilt; rel = $capBuilt; stale = 'win_only.h'; expect = 'is older than win_only.h' },
    @{ name = 'a newer header included only off Windows leaves the Windows build current'; built = $capBuilt; rel = $capBuilt; stale = 'posix_only.h'; expect = '' },
    @{ name = 'a newer file no list names leaves the Windows build current'; built = $capBuilt; rel = $capBuilt; stale = 'README.md'; expect = '' },
    @{ name = 'refuses a Release capturer from another build'; built = $capBuilt; rel = (New-FakePe 'screen_audio_test jul17' -Signed); expect = 'is not the current capturer build' },
    @{ name = 'refuses a missing capturer build'; built = $null; rel = $capBuilt; expect = 'No capturer build' },
    @{ name = 'refuses a Release folder with no capturer'; built = $capBuilt; rel = $null; expect = 'has no screen_audio_capturer.exe' }
)
foreach ($k in $capCases) {
    $c = New-CapturerCase $k.built $k.rel -Stale ([string]$k.stale)
    $why = CapturerRefusal $c
    if ($k.expect) { Check $k.name ($why.Contains($k.expect)) $why } else { Check $k.name ($why -eq '') $why }
    Remove-Item -LiteralPath $c.root -Recurse -Force
}

# A signature that is not the last thing in the file hides bytes from the digest.
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("hollow-pe-" + [guid]::NewGuid().ToString('N'))
$bad = New-FakePe 'ffmpeg n7.1' -Signed
[System.IO.File]::WriteAllBytes($tmp, [byte[]]($bad + [byte[]](1, 2, 3, 4)))
$why = ''
try { Get-PeContentDigest $tmp | Out-Null } catch { $why = "$($_.Exception.Message)" }
Check 'refuses a signature followed by more bytes' ($why.Contains('not at its end')) $why
Remove-Item -LiteralPath $tmp -Force

# release_provenance.py computes the same digest, unsigned and signed, aligned or not.
$py = $null
foreach ($cand in 'python3', 'python', 'py') {
    if (-not (Get-Command $cand -ErrorAction SilentlyContinue)) { continue }
    $out = & $cand -c "print('ok')" 2>$null
    if ($LASTEXITCODE -eq 0 -and "$out".Trim() -eq 'ok') { $py = $cand; break }
}
if ($py) {
    $dir = Join-Path ([System.IO.Path]::GetTempPath()) ("hollow-pe-py-" + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory $dir | Out-Null
    $files = @()
    foreach ($e in @(@('a', $mdkSrc), @('b', $signed['mdk.dll']), @('c', $script:FfSrc), @('d', $signed['ffmpeg.exe']))) {
        $f = Join-Path $dir $e[0]; [System.IO.File]::WriteAllBytes($f, [byte[]]$e[1]); $files += $f
    }
    $code = "import sys; sys.path.insert(0, sys.argv[1]); import release_provenance as r; [print(r.pe_content_digest(open(f, 'rb').read())) for f in sys.argv[2:]]"
    $pyOut = @(& $py -c $code $PSScriptRoot @files)
    $psOut = @($files | ForEach-Object { Get-PeContentDigest $_ })
    Check "release_provenance.py's PE digest agrees ($py)" (($pyOut -join ',') -eq ($psOut -join ',') -and $pyOut[0] -eq $pyOut[1]) "py $($pyOut -join ',') ps $($psOut -join ',')"
    Remove-Item -LiteralPath $dir -Recurse -Force
} else {
    Write-Host "SKIP the Python agreement check: no python on PATH" -ForegroundColor Yellow
}

Write-Host ""
if ($script:Failed.Count -gt 0) {
    Write-Host "$($script:Failed.Count) FAILED, $script:Passed passed" -ForegroundColor Red
    exit 1
}
Write-Host "All $script:Passed checks passed" -ForegroundColor Green
