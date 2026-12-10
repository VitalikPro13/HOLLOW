# Probe of a Windows WINDOW share's audio capture (#185), run against a
# screen_audio_capturer.exe with the argv the app uses for a window share
# (--mode pipe --window-hwnd <hwnd>) plus --levels, which logs the captured RMS
# level each second. Stand-in apps are never-shown WinForms windows in
# PowerShell processes that loop a quiet tone, noise or digital silence; a
# "host" process stands in for Hollow (plays the call voices and runs the
# capturer as its child, as hollow.exe does).
#
# Cases (PASS rule in brackets):
#   A  first share, the app opens audio 3 s after the share began
#      [silent before, the tone within 2 s of the app playing]
#   B  the same window shared again [the tone from the first second]
#   D  the app's audio process restarts under a new pid mid-share
#      [the tone before and after the restart]
#   E  a parent (digital silence) and its child (noise) both render
#      [the window share is as loud as an INCLUDE of the child alone: the
#       child is captured once, not twice (+3 to +6 dB)]
#   F  the shared app is ABOVE the Hollow stand-in (Explorer case)
#      [nothing captured: the host's tone never reaches the share]
#   G  the shared app is a CHILD of the Hollow stand-in (a browser Hollow
#      opened) [the host's tone never reaches the share]
#   H  Hollow's OWN window is shared while a child Hollow started plays (the
#      share-audio renderer, a browser it opened) [nothing captured]
#   I  an Explorer window: a stand-in named explorer.exe (not above the
#      capturer, as when Hollow's launcher has exited) plays, and so does an
#      app it started [nothing captured: a shell host's tree is the desktop]
#
# The Hollow stand-in runs as hollow.exe and the Explorer stand-in as
# explorer.exe (renamed copies of powershell.exe in -Dir), so the capturer
# judges them by the images it judges the real ones by.
#
# Needs a desktop session (a window handle, process loopback). From ssh, pass
# -Desktop: the script re-runs itself in the logged-in desktop session through
# a one-shot scheduled task (schtasks /it) and prints the result there. It never
# takes the foreground and plays nothing above -34 dBFS.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts\share_audio_window_probe.ps1 `
#     -Exe <path>\screen_audio_capturer.exe [-Dir D:\dev\share_audio_probe] [-Cases A,B,D,E,F,G] [-Desktop]
#
# Exit 0 = every case passed. Windows PowerShell 5.1.
param(
    [string]$Exe = '',
    [string]$Dir = (Join-Path $env:TEMP 'hollow_share_audio_probe'),
    [string[]]$Cases = @('A', 'B', 'D', 'E', 'F', 'G', 'H', 'I'),
    [switch]$Desktop,
    # Internal roles: the stand-in app and the stand-in Hollow.
    [string]$Role = 'main',
    [string]$Tag = '',
    [string]$Wav = '',
    [switch]$PlayNow,
    [string]$ChildRole = '',
    [string]$ChildTag = '',
    [string]$ChildWav = '',
    [string]$ShareTag = '',
    [string]$Case = '',
    [int]$Duration = 5,
    [switch]$OwnWindow,
    [string]$ChildImage = 'app'
)
$ErrorActionPreference = 'Continue'
# -File hands "-Cases A,B" over as one string.
$Cases = @($Cases | ForEach-Object { $_ -split ',' } | Where-Object { $_ })
$self = $MyInvocation.MyCommand.Path
$out = Join-Path $Dir 'out'

function Touch([string]$name) { New-Item -ItemType File -Force -Path (Join-Path $Dir $name) | Out-Null }
function Has([string]$name) { Test-Path (Join-Path $Dir $name) }

function Wait-File([string]$name, [int]$ms = 15000) {
    $f = Join-Path $Dir $name
    for ($i = 0; $i -lt ($ms / 100) -and -not (Test-Path $f); $i++) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path $f)) { throw "timed out waiting for $name" }
    for ($i = 0; $i -lt 20; $i++) {
        $line = Get-Content $f -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($line) { return $line }
        Start-Sleep -Milliseconds 50
    }
    throw "$name stayed empty"
}

# Start-Process joins its arguments with spaces and quotes none of them.
function Quote-Args([string[]]$a) { $a | ForEach-Object { if ($_ -match '\s') { '"' + $_ + '"' } else { $_ } } }

# Stand-ins run from a renamed copy of powershell.exe: the capturer matches a
# window's app by image name, so a stand-in named powershell.exe would also
# pull in any other PowerShell on the desktop that plays sound.
$appHost = Join-Path $Dir 'hollowprobeapp.exe'
$images = @{
    app = $appHost
    hollow = (Join-Path $Dir 'host\hollow.exe')
    explorer = (Join-Path $Dir 'shell\explorer.exe')
}

function Start-Role([string[]]$roleArgs, [string]$Image = 'app') {
    $base = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $self, '-Dir', $Dir, '-Exe', $Exe)
    Start-Process -FilePath $images[$Image] -WindowStyle Hidden -PassThru -ArgumentList (Quote-Args ($base + $roleArgs))
}

function Stop-Tree([int]$procId) {
    if ($procId -le 0) { return }
    Get-CimInstance Win32_Process -Filter "ParentProcessId=$procId" -ErrorAction SilentlyContinue |
        ForEach-Object { Stop-Tree ([int]$_.ProcessId) }
    Stop-Process -Id $procId -Force -ErrorAction SilentlyContinue
}

function Start-Capture([string]$name, [string[]]$capArgs, [int]$seconds) {
    $all = @('--mode', 'pipe', '--duration', "$seconds", '--levels') + $capArgs
    $p = Start-Process -FilePath $Exe -ArgumentList (Quote-Args $all) -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $out "$name.bin") -RedirectStandardError (Join-Path $out "$name.err")
    # A busy machine starves the mixer and the per-second levels come out short.
    try { $p.PriorityClass = 'AboveNormal' } catch {}
    return $p
}

# ---- role: a stand-in app with a window ------------------------------------
if ($Role -eq 'app') {
    Add-Type -AssemblyName System.Windows.Forms
    $form = New-Object System.Windows.Forms.Form
    $form.Text = "hollow-share-probe-$Tag"
    $hwnd = $form.Handle.ToInt64()
    $script:player = $null
    $script:child = $null
    $script:gen = 0
    function Play-Wav { if ($Wav -and -not $script:player) { $script:player = New-Object System.Media.SoundPlayer $Wav; $script:player.PlayLooping() } }
    function Spawn-Child {
        $script:gen++
        $t = "$ChildTag$($script:gen)"
        $a = @('-Role', $ChildRole, '-Tag', $t, '-Wav', $ChildWav, '-PlayNow', '-Duration', "$Duration")
        if ($ShareTag) { $a += @('-ShareTag', $ShareTag, '-Case', $Case) }
        $img = 'app'
        if ($ChildRole -eq 'host') { $img = 'hollow' }
        $script:child = Start-Role $a $img
    }
    if ($PlayNow) { Play-Wav }
    Set-Content -Path (Join-Path $Dir "hwnd_$Tag.txt") -Value "$hwnd $PID"
    if ($ChildRole) { Spawn-Child }
    while (-not (Has "stop_$Tag")) {
        if (Has "play_$Tag") { Play-Wav }
        if ((Has "respawn_$Tag") -and $script:child) {
            Remove-Item (Join-Path $Dir "respawn_$Tag") -Force
            Stop-Tree $script:child.Id
            Spawn-Child
        }
        Start-Sleep -Milliseconds 50
    }
    if ($script:player) { $script:player.Stop() }
    if ($script:child) { Stop-Tree $script:child.Id }
    exit 0
}

# ---- role: the Hollow stand-in ---------------------------------------------
# Plays the "call voices", optionally starts an app as its own child, and runs
# the capturer as its child on the window named by -ShareTag (-OwnWindow: its
# own window, which it then has).
if ($Role -eq 'host') {
    $player = New-Object System.Media.SoundPlayer $Wav
    $player.PlayLooping()
    $app = $null
    if ($ChildRole -eq 'app') {
        $app = Start-Role @('-Role', 'app', '-Tag', $ChildTag, '-Wav', $ChildWav, '-PlayNow')
    }
    $ownHwnd = 0
    if ($OwnWindow) {
        Add-Type -AssemblyName System.Windows.Forms
        $form = New-Object System.Windows.Forms.Form
        $form.Text = "hollow-share-probe-$Tag"
        $ownHwnd = $form.Handle.ToInt64()
    }
    Set-Content -Path (Join-Path $Dir "hwnd_$Tag.txt") -Value "$ownHwnd $PID"
    $hwnd = ((Wait-File "hwnd_$ShareTag.txt") -split ' ')[0]
    Start-Sleep -Milliseconds 800  # the sessions open
    $cap = Start-Capture $Case @('--window-hwnd', $hwnd) $Duration
    if (-not $cap.WaitForExit(($Duration + 15) * 1000)) { Stop-Process -Id $cap.Id -Force }
    $player.Stop()
    if ($app) { Touch "stop_$ChildTag"; Start-Sleep -Milliseconds 300; Stop-Tree $app.Id }
    Set-Content -Path (Join-Path $Dir "$Case.done") -Value 'done'
    exit 0
}

# ---- main ------------------------------------------------------------------
if (-not $Exe -or -not (Test-Path $Exe)) { Write-Output "no capturer at '$Exe'"; exit 2 }
$Exe = (Resolve-Path $Exe).Path
New-Item -ItemType Directory -Force -Path $Dir | Out-Null

if ($Desktop) {
    # Re-run in the logged-in desktop session, hidden, and wait for its result.
    Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
    $vbs = Join-Path $Dir 'run_probe.vbs'
    $cmd = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File ""$self"" -Exe ""$Exe"" -Dir ""$Dir"" -Cases $($Cases -join ',')"
    Set-Content -Path $vbs -Value ('CreateObject("WScript.Shell").Run "' + $cmd.Replace('"', '""') + '", 0, False')
    schtasks /create /tn hollow_share_audio_probe /tr "wscript.exe `"$vbs`"" /sc once /st 23:59 /it /f | Out-Null
    schtasks /run /tn hollow_share_audio_probe | Out-Null
    Start-Sleep -Seconds 2
    schtasks /delete /tn hollow_share_audio_probe /f | Out-Null
    $result = Join-Path $out 'RESULT'
    for ($i = 0; $i -lt 300 -and -not (Test-Path $result); $i++) { Start-Sleep -Seconds 1 }
    if (Test-Path (Join-Path $out 'probe.log')) { Get-Content (Join-Path $out 'probe.log') }
    if (-not (Test-Path $result)) { Write-Output 'probe did not finish'; exit 3 }
    exit ([int](Get-Content $result | Select-Object -First 1))
}

Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $out | Out-Null
foreach ($img in $images.Values) {
    if (-not (Test-Path $img)) {
        New-Item -ItemType Directory -Force -Path (Split-Path -Parent $img) | Out-Null
        Copy-Item (Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\powershell.exe') $img
    }
}
Get-ChildItem $Dir -File | Where-Object { $_.Name -match '^(play|stop|respawn|hwnd)_' -or $_.Name -like '*.done' } |
    Remove-Item -Force -ErrorAction SilentlyContinue
$log = Join-Path $out 'probe.log'
Set-Content -Path $log -Value ("share audio window probe " + (Get-Date).ToString('s') + " exe=$Exe")
function L([string]$m) { Add-Content -Path $log -Value $m }

# 48 kHz 16-bit stereo, 2 s: a 440 Hz tone and a fixed-seed noise, both
# about -37 dBFS RMS, and digital silence.
function Write-Wav([string]$path, [scriptblock]$sample) {
    $rate = 48000; $n = $rate * 2
    $ms = New-Object System.IO.MemoryStream
    $bw = New-Object System.IO.BinaryWriter $ms
    $bw.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $bw.Write([int](36 + $n * 4))
    $bw.Write([Text.Encoding]::ASCII.GetBytes('WAVEfmt ')); $bw.Write([int]16)
    $bw.Write([int16]1); $bw.Write([int16]2); $bw.Write([int]$rate); $bw.Write([int]($rate * 4))
    $bw.Write([int16]4); $bw.Write([int16]16)
    $bw.Write([Text.Encoding]::ASCII.GetBytes('data')); $bw.Write([int]($n * 4))
    for ($i = 0; $i -lt $n; $i++) { $s = [int16](& $sample $i); $bw.Write($s); $bw.Write($s) }
    $bw.Flush(); [IO.File]::WriteAllBytes($path, $ms.ToArray())
}
$tone = Join-Path $Dir 'tone.wav'
$noise = Join-Path $Dir 'noise.wav'
$silence = Join-Path $Dir 'silence.wav'
Write-Wav $tone { param($i) 650 * [Math]::Sin(2 * [Math]::PI * 440 * $i / 48000) }
$rng = New-Object System.Random 185
Write-Wav $noise { param($i) $rng.Next(-1126, 1127) }
Write-Wav $silence { param($i) 0 }

function Get-Levels([string]$name) {
    $levels = @{}
    $err = Join-Path $out "$name.err"
    if (Test-Path $err) {
        foreach ($line in Get-Content $err) {
            if ($line -match '^\[LEVEL\] s=(\d+) rms_dbfs=(-?[0-9.]+)') { $levels[[int]$Matches[1]] = [double]$Matches[2] }
        }
    }
    return $levels
}
function Show([string]$name, $levels) {
    $row = ($levels.Keys | Sort-Object | ForEach-Object { "s{0}={1}" -f $_, $levels[$_] }) -join ' '
    L "  $name levels: $row"
}
function Loud($levels, [int[]]$secs) { foreach ($s in $secs) { if (-not $levels.ContainsKey($s) -or $levels[$s] -lt -50) { return $false } }; return $true }
function Quiet($levels, [int[]]$secs) { foreach ($s in $secs) { if (-not $levels.ContainsKey($s) -or $levels[$s] -gt -60) { return $false } }; return $true }
function Mean($levels, [int[]]$secs) { $sum = 0.0; foreach ($s in $secs) { $sum += $levels[$s] }; return $sum / $secs.Count }

$results = [ordered]@{}
function Verdict([string]$c, [bool]$ok, [string]$why) {
    $results[$c] = $ok
    L ("{0} {1}: {2}" -f $(if ($ok) { 'PASS' } else { 'FAIL' }), $c, $why)
}
function Stop-Apps { Get-ChildItem $Dir -Filter 'hwnd_*.txt' | ForEach-Object { Touch ('stop_' + $_.BaseName.Substring(5)) }; Start-Sleep -Milliseconds 600 }

$t1 = $null
try {
    if ($Cases -contains 'A' -or $Cases -contains 'B') {
        $t1 = Start-Role @('-Role', 'app', '-Tag', 'T1', '-Wav', $tone)
        $hw = ((Wait-File 'hwnd_T1.txt') -split ' ')[0]
        if ($Cases -contains 'A') {
            L 'A first share, the app opens audio 3 s after the share began'
            $p = Start-Capture 'A' @('--window-hwnd', $hw) 9
            Start-Sleep -Milliseconds 3000
            Touch 'play_T1'
            $p.WaitForExit(25000) | Out-Null
            $lv = Get-Levels 'A'; Show 'A' $lv
            $first = ($lv.Keys | Sort-Object | Where-Object { $lv[$_] -ge -50 } | Select-Object -First 1)
            Verdict 'A' ((Quiet $lv @(0, 1)) -and (Loud $lv @(5, 6, 7))) "silent at s0-s1, first loud second s$first (tone from about s3)"
        }
        if ($Cases -contains 'B') {
            Touch 'play_T1'
            Start-Sleep -Milliseconds 500
            L 'B the same window shared again'
            $p = Start-Capture 'B' @('--window-hwnd', $hw) 4
            $p.WaitForExit(20000) | Out-Null
            $lv = Get-Levels 'B'; Show 'B' $lv
            Verdict 'B' (Loud $lv @(0, 1, 2)) 'loud from s0'
        }
        Stop-Apps
    }

    if ($Cases -contains 'D') {
        L 'D the audio process restarts under a new pid mid-share'
        $t2 = Start-Role @('-Role', 'app', '-Tag', 'T2', '-ChildRole', 'app', '-ChildTag', 'C', '-ChildWav', $tone)
        $hw = ((Wait-File 'hwnd_T2.txt') -split ' ')[0]
        $c1 = ((Wait-File 'hwnd_C1.txt') -split ' ')[1]
        Start-Sleep -Milliseconds 800
        $p = Start-Capture 'D' @('--window-hwnd', $hw) 11
        Start-Sleep -Milliseconds 3000
        Touch 'respawn_T2'
        $c2 = ((Wait-File 'hwnd_C2.txt') -split ' ')[1]
        L "  audio pid $c1 -> $c2"
        $p.WaitForExit(25000) | Out-Null
        $lv = Get-Levels 'D'; Show 'D' $lv
        Verdict 'D' ((Loud $lv @(0, 1, 2)) -and (Loud $lv @(8, 9))) 'loud before the restart and again by s8'
        Stop-Apps
    }

    if ($Cases -contains 'E') {
        L 'E a parent and its child both render: the child is captured once'
        $pp = Start-Role @('-Role', 'app', '-Tag', 'P', '-Wav', $silence, '-PlayNow', '-ChildRole', 'app', '-ChildTag', 'Q', '-ChildWav', $noise)
        $hw = ((Wait-File 'hwnd_P.txt') -split ' ')[0]
        $q = ((Wait-File 'hwnd_Q1.txt') -split ' ')[1]
        Start-Sleep -Milliseconds 1000
        $p = Start-Capture 'E_ref' @('--pid', $q) 5
        $p.WaitForExit(20000) | Out-Null
        $p = Start-Capture 'E' @('--window-hwnd', $hw) 5
        $p.WaitForExit(20000) | Out-Null
        $ref = Get-Levels 'E_ref'; Show 'E_ref' $ref
        $lv = Get-Levels 'E'; Show 'E' $lv
        $ok = (Loud $ref @(1, 2, 3)) -and (Loud $lv @(1, 2, 3))
        $delta = 0.0
        if ($ok) { $delta = (Mean $lv @(1, 2, 3)) - (Mean $ref @(1, 2, 3)) }
        Verdict 'E' ($ok -and [Math]::Abs($delta) -lt 1.5) ("window share minus the child alone = {0:N1} dB (twice = +3 to +6)" -f $delta)
        Stop-Apps
    }

    if ($Cases -contains 'F') {
        L 'F the shared app is above the Hollow stand-in'
        $w = Start-Role @('-Role', 'app', '-Tag', 'W', '-Wav', $silence, '-PlayNow', '-ChildRole', 'host', '-ChildTag', 'H', '-ChildWav', $tone, '-ShareTag', 'W', '-Case', 'F', '-Duration', '5')
        Wait-File 'F.done' 40000 | Out-Null
        $lv = Get-Levels 'F'; Show 'F' $lv
        Verdict 'F' (Quiet $lv @(0, 1, 2, 3)) "the host's tone never reaches the share"
        Stop-Apps
    }

    if ($Cases -contains 'G') {
        L 'G the shared app is a child of the Hollow stand-in'
        $h = Start-Role @('-Role', 'host', '-Tag', 'H2', '-Wav', $tone, '-ChildRole', 'app', '-ChildTag', 'W2', '-ChildWav', $silence, '-ShareTag', 'W2', '-Case', 'G', '-Duration', '5') 'hollow'
        Wait-File 'G.done' 40000 | Out-Null
        $lv = Get-Levels 'G'; Show 'G' $lv
        Verdict 'G' (Quiet $lv @(0, 1, 2, 3)) "the host's tone never reaches the share"
        Stop-Apps
    }

    if ($Cases -contains 'H') {
        L "H Hollow's own window is shared while a child it started plays"
        $h = Start-Role @('-Role', 'host', '-Tag', 'H3', '-Wav', $silence, '-OwnWindow', '-ChildRole', 'app', '-ChildTag', 'K', '-ChildWav', $tone, '-ShareTag', 'H3', '-Case', 'H', '-Duration', '5') 'hollow'
        Wait-File 'H.done' 40000 | Out-Null
        $lv = Get-Levels 'H'; Show 'H' $lv
        Verdict 'H' (Quiet $lv @(0, 1, 2, 3)) "the child's tone never reaches the share"
        Stop-Apps
    }

    if ($Cases -contains 'I') {
        L 'I an Explorer window whose explorer.exe plays, as does an app it started'
        $x = Start-Role @('-Role', 'app', '-Tag', 'X', '-Wav', $tone, '-PlayNow', '-ChildRole', 'app', '-ChildTag', 'Y', '-ChildWav', $tone) 'explorer'
        $hw = ((Wait-File 'hwnd_X.txt') -split ' ')[0]
        Wait-File 'hwnd_Y1.txt' | Out-Null
        Start-Sleep -Milliseconds 1000
        $p = Start-Capture 'I' @('--window-hwnd', $hw) 5
        $p.WaitForExit(20000) | Out-Null
        $lv = Get-Levels 'I'; Show 'I' $lv
        Verdict 'I' (Quiet $lv @(0, 1, 2, 3)) "neither the stand-in shell's nor its app's tone reaches the share"
        Stop-Apps
    }
} catch {
    L "ERROR: $_"
    $results['error'] = $false
} finally {
    Stop-Apps
    Get-ChildItem $out -Filter '*.err' | ForEach-Object {
        L "=== $($_.Name)"
        Get-Content $_.FullName | Select-String -Pattern 'AudioSession|Per-app|INCLUDE|REFUSE|MultiCapturer|now renders|exited|no longer|Activation|FAILED|ERROR' |
            ForEach-Object { L "  $($_.Line)" }
    }
}

$failed = @($results.Keys | Where-Object { -not $results[$_] })
L ("RESULT: {0}/{1} passed{2}" -f ($results.Count - $failed.Count), $results.Count, $(if ($failed) { "; failed: $($failed -join ', ')" } else { '' }))
$code = 0
if ($failed) { $code = 1 }
Set-Content -Path (Join-Path $out 'RESULT') -Value $code
Get-Content $log
exit $code
