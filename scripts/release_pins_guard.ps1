# The native binaries a Windows release ships beside hollow.exe that come from outside
# the repo's own build: ffmpeg (decodes peer media after a tap), OpenSSL's libcrypto
# (SQLCipher) and the mdk SDK's DLLs (video playback). CMake already refuses a
# mismatched ffmpeg or libcrypto, and the mdk archive, at configure time; this checks
# the Release folder that is actually signed and packed, which can hold files from an
# older build (install never deletes). Dot-sourced by build_release.ps1; the pins are
# third_party/ffmpeg/ffmpeg_pins.txt (win-x64), third_party/openssl/openssl_win64_pin.txt
# and third_party/mdk/mdk_windows_x64_dlls.txt (checked against mdk_pin.cmake).
# Windows PowerShell 5.1: no pwsh-only syntax.
#
# The Release copies are compared by PE content digest, because sign_release.ps1 signs
# every .exe and .dll in place: the digest leaves out exactly what Authenticode signing
# rewrites (checksum, certificate directory, the signature itself), so it is the same
# before and after signing. scripts/release_provenance.py computes the same digest.

function Get-PinnedFfmpegSha256([string]$Repo) {
    $file = Join-Path $Repo 'third_party\ffmpeg\ffmpeg_pins.txt'
    $hits = @(Get-Content -LiteralPath $file | Where-Object { $_ -cmatch '^win-x64\s+([0-9a-f]{64})\s+https://\S+\s*$' })
    if ($hits.Count -ne 1) { throw "expected exactly one win-x64 line in $file" }
    return ($hits[0].Trim() -split '\s+')[1]
}

# Returns @(version, sha256) of the pinned libcrypto-3-x64.dll.
function Get-PinnedOpenSsl([string]$Repo) {
    $file = Join-Path $Repo 'third_party\openssl\openssl_win64_pin.txt'
    $hits = @(Get-Content -LiteralPath $file | Where-Object { $_ -cmatch '^[0-9]+\.[0-9]+\.[0-9]+\s+[0-9a-f]{64}\s*$' })
    if ($hits.Count -ne 1) { throw "expected exactly one '<version> <sha256>' line in $file" }
    $f = $hits[0].Trim() -split '\s+'
    return , @($f[0], $f[1])
}

# Returns @{ dlls = ordered name -> sha256 } after checking the archive line against
# mdk_pin.cmake, so the DLL pins cannot outlive an mdk bump.
function Get-PinnedMdkDlls([string]$Repo) {
    $file = Join-Path $Repo 'third_party\mdk\mdk_windows_x64_dlls.txt'
    $lines = @(Get-Content -LiteralPath $file | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' -and -not $_.StartsWith('#') })
    $arch = @($lines | Where-Object { $_ -cmatch '^archive\s' })
    if ($arch.Count -ne 1 -or $arch[0] -cnotmatch '^archive\s+([0-9]+\.[0-9]+\.[0-9]+)\s+([0-9a-f]{64})$') { throw "expected exactly one 'archive <version> <sha256>' line in $file" }
    $version = $Matches[1]; $archSha = $Matches[2]
    $cmake = Get-Content -LiteralPath (Join-Path $Repo 'third_party\mdk\mdk_pin.cmake') -Raw
    $cv = [regex]::Match($cmake, 'set\(HOLLOW_MDK_VERSION "([0-9.]+)"\)').Groups[1].Value
    $cw = [regex]::Match($cmake, 'if\(WIN32\)\s*set\(_hollow_mdk_asset "[^"]+"\)\s*set\(_hollow_mdk_file "[^"]+"\)\s*set\(_hollow_mdk_sha256 "([0-9a-f]{64})"\)').Groups[1].Value
    if ($cv -ne $version -or $cw -ne $archSha) { throw "$file names mdk $version $archSha, mdk_pin.cmake $cv ${cw}; re-extract the pinned archive" }
    $dlls = [ordered]@{}
    foreach ($l in $lines) {
        if ($l -cmatch '^archive\s') { continue }
        if ($l -cnotmatch '^([A-Za-z0-9_.-]+\.dll)\s+([0-9a-f]{64})$') { throw "bad line in ${file}: $l" }
        if ($dlls.Contains($Matches[1])) { throw "$($Matches[1]) is pinned twice in $file" }
        $dlls[$Matches[1]] = $Matches[2]
    }
    if ($dlls.Count -eq 0 -or -not $dlls.Contains('mdk.dll')) { throw "$file pins no mdk.dll" }
    return @{ version = $version; dlls = $dlls }
}

function Get-Sha256Hex([byte[]]$Bytes) {
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { return (($sha.ComputeHash($Bytes) | ForEach-Object { $_.ToString('x2') }) -join '') } finally { $sha.Dispose() }
}

# sha256 of a PE file with the checksum and certificate directory zeroed, a trailing
# signature cut off, and the rest zero-padded to 8 bytes: signing pads the file to the
# 8-byte boundary the certificate table needs, so the unsigned copy is padded the same.
# Throws on anything that is not a PE file or whose signature is not last.
function Get-PeContentDigest([string]$Path) {
    $b = [System.IO.File]::ReadAllBytes($Path)
    if ($b.Length -lt 0x40 -or $b[0] -ne 0x4D -or $b[1] -ne 0x5A) { throw "$Path is not a PE file" }
    $pe = [BitConverter]::ToInt32($b, 0x3C)
    if ($pe -lt 0 -or $pe + 24 + 2 -gt $b.Length -or [BitConverter]::ToUInt32($b, $pe) -ne 0x00004550) { throw "$Path has no PE header" }
    $opt = $pe + 24
    $magic = [BitConverter]::ToUInt16($b, $opt)
    if ($magic -eq 0x20B) { $dd = $opt + 112 } elseif ($magic -eq 0x10B) { $dd = $opt + 96 } else { throw "$Path has an unknown optional header" }
    $certDir = $dd + 4 * 8
    if ($certDir + 8 -gt $b.Length) { throw "$Path has a truncated header" }
    $certOff = [BitConverter]::ToUInt32($b, $certDir)
    $certSize = [BitConverter]::ToUInt32($b, $certDir + 4)
    for ($i = 0; $i -lt 4; $i++) { $b[$opt + 64 + $i] = 0 }
    for ($i = 0; $i -lt 8; $i++) { $b[$certDir + $i] = 0 }
    $len = $b.Length
    if ($certSize -ne 0) {
        if ([uint64]$certOff + [uint64]$certSize -ne [uint64]$b.Length) { throw "$Path carries a signature that is not at its end" }
        $len = [int]$certOff
    }
    $body = New-Object byte[] ([int]([Math]::Ceiling($len / 8.0) * 8))
    [Array]::Copy($b, $body, $len)
    return Get-Sha256Hex $body
}

function Get-FileSha256Lower([string]$Path) {
    (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# The Release copy is the pinned source, signed by us or not yet signed.
function Assert-SameBinary([string]$Label, [string]$Source, [string]$Pin, [string]$Release) {
    if (-not (Test-Path -LiteralPath $Source)) { throw "$Label source $Source is missing" }
    $got = Get-FileSha256Lower $Source
    if ($got -ne $Pin) { throw "$Label source $Source has sha256 $got, not the pinned $Pin." }
    if (-not (Test-Path -LiteralPath $Release)) { throw "The Release folder has no $(Split-Path -Leaf $Release) ($Label)." }
    if ((Get-PeContentDigest $Release) -ne (Get-PeContentDigest $Source)) {
        throw "Release $(Split-Path -Leaf $Release) is not the pinned $Label ($Pin). Rebuild into a clean folder."
    }
}

# The share audio capturer is built from the repo (scripts\build_screen_audio.ps1), not
# pinned, and flutter build only copies whatever build it finds: the Release copy must
# be that build, and the build newer than every source it is made from (#185).
# The quoted includes a Windows build of $Text compiles. Blocks under a macro whose state
# on Windows is known (_WIN32 defined; __linux__, __APPLE__ not) count only when taken;
# any other condition counts as taken, so a header is never left out by guesswork.
function Get-WindowsIncludes([string]$Text) {
    $known = @{ '_WIN32' = $true; '_WIN64' = $true; '_MSC_VER' = $true; '__linux__' = $false; '__APPLE__' = $false; '__unix__' = $false; '__ANDROID__' = $false; 'HAVE_X11' = $false }
    $stack = [System.Collections.Generic.List[hashtable]]::new()
    $out = [System.Collections.Generic.List[string]]::new()
    foreach ($line in ($Text -split "`n")) {
        if ($line -match '^\s*#\s*(ifdef|ifndef)\s+(\w+)') {
            if ($known.ContainsKey($Matches[2])) { $stack.Add(@{ known = $true; taken = ($known[$Matches[2]] -eq ($Matches[1] -eq 'ifdef')) }) }
            else { $stack.Add(@{ known = $false; taken = $true }) }
        } elseif ($line -match '^\s*#\s*if\b') {
            $stack.Add(@{ known = $false; taken = $true })
        } elseif ($line -match '^\s*#\s*elif\b') {
            if ($stack.Count) { $stack[$stack.Count - 1] = @{ known = $false; taken = $true } }
        } elseif ($line -match '^\s*#\s*else\b') {
            if ($stack.Count -and $stack[$stack.Count - 1].known) { $stack[$stack.Count - 1].taken = -not $stack[$stack.Count - 1].taken }
        } elseif ($line -match '^\s*#\s*endif\b') {
            if ($stack.Count) { $stack.RemoveAt($stack.Count - 1) }
        } elseif ($line -match '^\s*#\s*include\s+"([^"]+)"') {
            if (-not @($stack | Where-Object { -not $_.taken }).Count) { $out.Add($Matches[1]) }
        }
    }
    return , $out
}

# The files the Windows capturer build compiles: CMakeLists.txt, its COMMON_SOURCES and
# if(WIN32) lists, and every header those include from the repo (followed transitively).
# A Linux- or macOS-only source never makes the Windows build stale.
function Get-CapturerWindowsSources([string]$App) {
    $cmake = Join-Path $App 'CMakeLists.txt'
    if (-not (Test-Path -LiteralPath $cmake)) { throw "No capturer CMakeLists.txt at $cmake." }
    $text = [System.IO.File]::ReadAllText($cmake)
    $common = [regex]::Match($text, '(?s)set\(COMMON_SOURCES(.*?)\)')
    $win = [regex]::Match($text, '(?s)if\(WIN32\)\s*list\(APPEND COMMON_SOURCES(.*?)\)')
    if (-not $common.Success -or -not $win.Success) { throw 'Cannot read the capturer source lists from CMakeLists.txt.' }
    $files = [System.Collections.Generic.List[string]]::new()
    $files.Add((Resolve-Path -LiteralPath $cmake).Path)
    foreach ($name in (($common.Groups[1].Value + ' ' + $win.Groups[1].Value) -split '\s+' | Where-Object { $_ })) {
        $f = Join-Path $App $name
        if (-not (Test-Path -LiteralPath $f)) { throw "CMakeLists.txt names $name, which does not exist." }
        $files.Add((Resolve-Path -LiteralPath $f).Path)
    }
    # Quoted includes resolve beside the including file, then the target's include dirs.
    $dirs = @($App, (Join-Path $App '../../windows'))
    for ($i = 0; $i -lt $files.Count; $i++) {
        if ($files[$i] -like '*CMakeLists.txt') { continue }
        foreach ($inc in (Get-WindowsIncludes ([System.IO.File]::ReadAllText($files[$i])))) {
            foreach ($d in @((Split-Path -Parent $files[$i])) + $dirs) {
                $h = Join-Path $d $inc
                if (Test-Path -LiteralPath $h) {
                    $full = (Resolve-Path -LiteralPath $h).Path
                    if (-not $files.Contains($full)) { $files.Add($full) }
                    break
                }
            }
        }
    }
    return @($files | ForEach-Object { Get-Item -LiteralPath $_ })
}

function Assert-CapturerCurrent([string]$Dir, [string]$Repo) {
    $app = Join-Path $Repo 'packages/flutter_webrtc/test_apps/screen_audio_test'
    $built = Join-Path $app 'build/Release/screen_audio_test.exe'
    if (-not (Test-Path -LiteralPath $built)) { throw "No capturer build at $built. Run scripts\build_screen_audio.ps1." }
    $at = (Get-Item -LiteralPath $built).LastWriteTimeUtc
    $sources = Get-CapturerWindowsSources $app
    $newer = @($sources | Where-Object { $_.LastWriteTimeUtc -gt $at })
    if ($newer.Count -gt 0) { throw "The capturer build is older than $($newer[0].Name). Run scripts\build_screen_audio.ps1." }
    $rel = Join-Path $Dir 'screen_audio_capturer.exe'
    if (-not (Test-Path -LiteralPath $rel)) { throw 'The Release folder has no screen_audio_capturer.exe.' }
    if ((Get-PeContentDigest $rel) -ne (Get-PeContentDigest $built)) {
        throw 'Release screen_audio_capturer.exe is not the current capturer build. Rebuild into a clean folder.'
    }
    Write-Host "Capturer OK: built after its $($sources.Count) sources" -ForegroundColor Green
}

# Throws unless the Release folder's ffmpeg.exe, libcrypto-3-x64.dll and mdk DLLs are the
# pinned builds. A libssl-3-x64.dll, or an mdk or ffmpeg-N DLL no pin names, left by an
# older build is removed: nothing in the bundle loads it.
function Assert-ReleasePins([string]$Dir, [string]$Repo, [string]$OpenSslBin = 'C:\Program Files\OpenSSL-Win64\bin', [string]$MdkBin = '') {
    if (-not $MdkBin) { $MdkBin = Join-Path $Repo 'windows\flutter\ephemeral\.plugin_symlinks\fvp\windows\mdk-sdk\bin\x64' }
    $ffPin = Get-PinnedFfmpegSha256 $Repo
    Assert-SameBinary 'ffmpeg' (Join-Path $Repo 'vendor\ffmpeg\ffmpeg-win-x64.exe') $ffPin (Join-Path $Dir 'ffmpeg.exe')

    $ossl = Get-PinnedOpenSsl $Repo
    Assert-SameBinary "OpenSSL $($ossl[0]) libcrypto" (Join-Path $OpenSslBin 'libcrypto-3-x64.dll') $ossl[1] (Join-Path $Dir 'libcrypto-3-x64.dll')

    $mdk = Get-PinnedMdkDlls $Repo
    foreach ($name in $mdk.dlls.Keys) {
        Assert-SameBinary "mdk $($mdk.version) $name" (Join-Path $MdkBin $name) $mdk.dlls[$name] (Join-Path $Dir $name)
    }

    $stale = @(Get-ChildItem -LiteralPath $Dir -File | Where-Object {
        $_.Name -eq 'libssl-3-x64.dll' -or ($_.Name -match '^(ffmpeg-[0-9]+|mdk(-[A-Za-z0-9]+)?)\.dll$' -and -not $mdk.dlls.Contains($_.Name))
    })
    foreach ($f in $stale) {
        Remove-Item -LiteralPath $f.FullName -Force
        Write-Host "Removed $($f.Name) left by an older build; it is no longer shipped." -ForegroundColor Yellow
    }
    Write-Host "Pins OK: ffmpeg $ffPin, OpenSSL $($ossl[0]) libcrypto $($ossl[1]), mdk $($mdk.version) ($($mdk.dlls.Count) DLLs)" -ForegroundColor Green
}
