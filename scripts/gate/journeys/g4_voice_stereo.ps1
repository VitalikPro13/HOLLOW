# G4 (regression gate): stereo voice per audio mode, Windows to Windows, driven from the Mac.
#
#   pwsh scripts/gate/journeys/g4_voice_stereo.ps1 -OutDir <dir> [-SkipBuild] [-PcTree <name>]
#
# A DM call between two Windows fleet peers on the PC. a's mic is the VB-Audio cable; the
# PC plays a synthetic reference clip into it while it records what b (muted) plays. Per Call
# quality (Voice = mono Opus, Music = stereo Opus) and noise suppression (off, RNNoise,
# DPDFNet; "off" = the chain's off, which turns WebRTC's own NS on) the far end is compared with
# the clip and its two ears with each other (scripts/gate/voice/analyze_voice.py). #205
# (0.15.1): in stereo one ear carried the unprocessed mic (with DPDFNet ~51 ms ahead).
# One call per variant, noise suppression set between calls: a mid-call switch re-captures
# the mic and the far end then came out identical in both ears even on 0.15.1, so the
# stereo path went untested (music_*.identical_pct = 100 fails the gate for that reason).
#
# Writes <OutDir>/G4.json (SEAM 1). Exit 0 = numbers were measured (pass/fail is the verdict
# tool's call against scripts/gate/checks/G4.json), non-zero = could not measure.
# -PcTree = the PC tree whose fleet build runs: a path, or a name under D:\dev\wt (default
# FLEET_PC_TREE, else D:\dev\wt\<this folder>, as run_gate.ps1). Without -SkipBuild this tree
# is pc_synced there and built first. GATE_COMMIT/GATE_BUILD name the build in G4.json when
# set (run_gate.ps1 sets them). A measurement run holds the pc-fleet lease for its whole run
# (the caller takes it).
# Needs on the Mac: pwsh, ssh/scp to `pc`, python3 with numpy (GATE_PYTHON, or a venv this
# script makes under build/gate). On the PC: Visual Studio C++ tools, the VB-Audio cable and the
# "MOTIV Mix Virtual Input" endpoint (a silent virtual output).
param(
    [Parameter(Mandatory)][string]$OutDir,
    [switch]$SkipBuild,
    [string]$PcTree = $(if ($env:FLEET_PC_TREE) { $env:FLEET_PC_TREE } else { '' }),
    # Fleet letters on the PC (a Mac-driven run takes no FLEET_LANE; G1-G3 use a,b,c).
    [string]$Letters = 'd,e',
    [string]$Relay = $(if ($env:GATE_RELAY) { $env:GATE_RELAY } else { 'relay.anonlisten.com' }),
    [string]$PcHost = $(if ($env:FLEET_PC_SSH) { $env:FLEET_PC_SSH } elseif ($env:PC_HOST) { $env:PC_HOST } else { 'pc' })
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$voiceDir = Join-Path $repo 'scripts/gate/voice'
$scenario = Join-Path $repo 'scripts/probe_scenarios/fleet/gate_g4_voice.json'
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$started = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
$a, $b = $Letters.Split(',')
if (-not $PcTree) { $PcTree = Split-Path -Leaf $repo }
$tree = if ($PcTree.Contains('\')) { $PcTree } else { "D:\dev\wt\$PcTree" }
$treeFwd = $tree.Replace('\', '/')
$rig = 'D:\dev\gate\voice'
$notes = [System.Collections.Generic.List[string]]::new()
$log = Join-Path $OutDir 'g4.log'

function Say($m) { $line = "$(Get-Date -Format 'HH:mm:ss') $m"; Write-Host $line; Add-Content $log $line }
function Pc([string]$cmd) {
    $o = & ssh -o ConnectTimeout=15 -o BatchMode=yes $PcHost $cmd 2>&1
    if ($LASTEXITCODE -ne 0) { throw "pc: $cmd -> $($o | Out-String)" }
    return $o
}
function Fleet([string]$name, [string[]]$fleetArgs) {
    $env:FLEET_BACKEND = 'macos'
    $env:FLEET_PC_TREE = $tree
    $out = Join-Path $OutDir "$name.log"
    & pwsh -NoProfile -File (Join-Path $repo 'scripts/fleet.ps1') @fleetArgs -Relay $Relay -AllowProduction *> $out
    $rc = $LASTEXITCODE
    Say "fleet $name rc=$rc"
    return $rc
}
function Write-Result($metrics, [int]$code) {
    $commit = if ($env:GATE_COMMIT) { $env:GATE_COMMIT } else { 'unknown' }
    if ($commit -eq 'unknown') { try { $commit = ((Pc "Get-Content -Raw '$tree\build\gate\BUILT_FROM.txt' -ErrorAction Stop") -join '').Trim() } catch {
        try { $commit = ((Pc "git -C '$tree' rev-parse HEAD") -join '').Trim() } catch { $notes.Add('build commit unknown') }
    } }
    $build = if ($env:GATE_BUILD) { $env:GATE_BUILD } else { 'unknown' }
    if ($build -eq 'unknown') { try { $build = ((Pc "(Select-String -Path '$tree\pubspec.yaml' -Pattern '^version:\s*(\S+)').Matches[0].Groups[1].Value") -join '').Trim() } catch {} }
    $doc = [ordered]@{
        journey = 'G4'; title = 'Stereo voice per audio mode'; commit = $commit; build = $build
        started_utc = $started; peers = [ordered]@{ a = 'win'; b = 'win' }
        metrics = $metrics; notes = @($notes)
    }
    $doc | ConvertTo-Json -Depth 5 | Set-Content -Path (Join-Path $OutDir 'G4.json') -Encoding utf8
    Say "wrote G4.json ($($metrics.Count) metrics), exit $code"
    exit $code
}

# Python with numpy for the clip and the analysis.
function Get-Python {
    if ($env:GATE_PYTHON) { return $env:GATE_PYTHON }
    & python3 -I -c 'import numpy' 2>$null
    if ($LASTEXITCODE -eq 0) { return 'python3' }
    $venv = Join-Path $repo 'build/gate/venv'
    $py = Join-Path $venv 'bin/python'
    if (-not (Test-Path $py)) {
        Say "making $venv (numpy)"
        & python3 -m venv $venv
        & $py -m pip install --quiet numpy
        if ($LASTEXITCODE -ne 0) { throw 'pip install numpy failed' }
    }
    return $py
}

try {
    $py = Get-Python
    $notes.Add("numpy $((& $py -I -c 'import numpy; print(numpy.__version__)') -join '')")

    # The reference clip: made here, the same bytes every run (seeded).
    $clip = Join-Path $OutDir 'clip.wav'
    & $py -I (Join-Path $voiceDir 'make_clip.py') $clip | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'make_clip failed' }
    $clipHash = (Get-FileHash $clip -Algorithm SHA256).Hash.Substring(0, 12).ToLower()
    $notes.Add("clip sha256 $clipHash")

    if (-not $SkipBuild) {
        Say "pc_sync $PcTree"
        $env:PC_HOST = $PcHost
        & bash (Join-Path $repo 'scripts/pc_sync.sh') (Split-Path -Leaf $tree) $repo *> (Join-Path $OutDir 'pc_sync.log')
        if ($LASTEXITCODE -ne 0) { throw 'pc_sync failed' }
        $env:FLEET_BACKEND = 'macos'; $env:FLEET_PC_TREE = $tree
        & bash (Join-Path $repo 'scripts/lease.sh') run pc-build --who g4 --tree $repo -- `
            pwsh -NoProfile -File (Join-Path $repo 'scripts/fleet.ps1') -Build -Peers "windows:$a,windows:$b" -Relay $Relay -AllowProduction *> (Join-Path $OutDir 'build.log')
        if ($LASTEXITCODE -ne 0) { throw 'fleet build failed (build.log)' }
        $head = (& git -C $repo rev-parse HEAD).Trim()
        $dirty = if ((& git -C $repo status --porcelain --untracked-files=no) ) { '+dirty' } else { '' }
        Pc "New-Item -ItemType Directory -Force '$tree\build\gate' | Out-Null; Set-Content -NoNewline -Path '$tree\build\gate\BUILT_FROM.txt' -Value '$head$dirty'" | Out-Null
    }

    # The PC rig lives outside every tree, so any build (0.15.1 included) runs the same one.
    $srcHash = (Get-FileHash (Join-Path $voiceDir 'gate_audio.cpp') -Algorithm SHA256).Hash.Substring(0, 12).ToLower()
    $exe = "$rig\gate_audio_$srcHash.exe"
    if (((Pc "Test-Path '$exe'") -join '').Trim() -ne 'True') {
        Say "building $exe"
        Pc "New-Item -ItemType Directory -Force '$rig\src' | Out-Null" | Out-Null
        & scp -q (Join-Path $voiceDir 'gate_audio.cpp') (Join-Path $voiceDir 'build_gate_audio.ps1') "${PcHost}:$($rig.Replace('\','/'))/src/"
        Pc "pwsh -NoProfile -File '$rig\src\build_gate_audio.ps1' -Out '$rig\src'; Copy-Item '$rig\src\gate_audio.exe' '$exe'" | Out-Null
    }
    $pcClip = "$rig\clip_$clipHash.wav"
    if (((Pc "Test-Path '$pcClip'") -join '').Trim() -ne 'True') {
        & scp -q $clip "${PcHost}:$($pcClip.Replace('\','/'))"
    }

    # Fresh identities each run: the friend request of an earlier run must not replay.
    if ((Fleet 'onboard' @('-Onboard', '-Fresh', '-Peers', "windows:$a,windows:$b")) -ne 0) { throw 'onboarding failed' }
    Pc "Remove-Item -Force -ErrorAction SilentlyContinue '$tree\build\fleet_out\$a\far_*.wav'" | Out-Null

    $run = Join-Path $OutDir 'gate_g4_voice.run.json'
    (Get-Content -Raw $scenario).Replace('${GATE_AUDIO}', $exe.Replace('\', '/')).Replace('${GATE_CLIP}', $pcClip.Replace('\', '/')) |
        Set-Content -Path $run -Encoding utf8
    $scRc = Fleet 'scenario' @('-ScenarioFile', $run, '-Peers', "a=windows:$a,b=windows:$b")
    Fleet 'stop' @('-Stop', '-Peers', "windows:$a,windows:$b") | Out-Null
    if ($scRc -ne 0) { $notes.Add("scenario exit $scRc") }

    foreach ($l in $a, $b) {
        $dst = Join-Path $OutDir "peers/$l"
        New-Item -ItemType Directory -Force -Path $dst | Out-Null
        & scp -q "${PcHost}:$treeFwd/build/fleet_out/$l/results.jsonl" "${PcHost}:$treeFwd/build/fleet/$l/hollow_debug.log" $dst 2>$null
    }
    $peerA = Join-Path $OutDir "peers/$a"
    & scp -q "${PcHost}:$treeFwd/build/fleet_out/$a/far_*.wav" $peerA 2>$null
    Pc "Remove-Item -Force -ErrorAction SilentlyContinue '$tree\build\fleet_out\$a\far_*.wav'" | Out-Null

    $fars = @(Get-ChildItem -Path $peerA -Filter 'far_*.wav' | ForEach-Object FullName)
    $metrics = [ordered]@{}
    if ($fars.Count) {
        $json = Join-Path $OutDir 'analysis.json'
        & $py -I (Join-Path $voiceDir 'analyze_voice.py') $clip @fars --json $json | Tee-Object -FilePath (Join-Path $OutDir 'analysis.txt') | Out-Null
        if ($LASTEXITCODE -ne 0) { throw 'analysis failed' }
        $an = Get-Content -Raw $json | ConvertFrom-Json
        foreach ($p in $an.metrics.PSObject.Properties) { $metrics[$p.Name] = $p.Value }
        foreach ($n in $an.notes) { $notes.Add($n) }
    }

    # Did each take run the noise suppression it names? capture_status after each take.
    $want = @{ off = 'off'; rnnoise = 'rnnoise'; dpdfnet = 'dpdfnet' }
    $resFile = Join-Path $peerA 'results.jsonl'
    if (Test-Path $resFile) {
        $variant = $null
        foreach ($line in Get-Content $resFile) {
            try { $r = $line | ConvertFrom-Json } catch { continue }
            if ($r.op -eq 'spawn' -and "$($r.message)" -match 'far_(\w+?)_(off|rnnoise|dpdfnet)\.wav') { $variant = "$($Matches[1])_$($Matches[2])"; $mode = $Matches[2]; continue }
            if ($r.op -eq 'capture_status' -and $variant) {
                $st = ("$($r.message)" -replace '^capture_status ', '') | ConvertFrom-Json
                $ok = $st.voice.engine -eq $want[$mode] -and $st.voice.state -eq 'ready' -and $st.rate -eq 48000
                $metrics["$variant.engine_ok"] = [int]$ok
                if (-not $ok) { $notes.Add("${variant}: chain engine $($st.voice.engine) state $($st.voice.state) fallback $($st.voice.fallback) rate $($st.rate)") }
                $variant = $null
            }
        }
    }
    $expected = foreach ($q in 'voice', 'music') { foreach ($m in 'off', 'rnnoise', 'dpdfnet') { "${q}_$m" } }
    $missing = @($expected | Where-Object { -not $metrics.Contains("$_.lr_corr") })
    if ($missing.Count) {
        $notes.Add("not measured: $($missing -join ', ')")
        Write-Result $metrics 2
    }
    Write-Result $metrics 0
} catch {
    $notes.Add("could not measure: $($_.Exception.Message)")
    Say "ERROR $($_.Exception.Message)"
    try { Fleet 'stop' @('-Stop', '-Peers', "windows:$a,windows:$b") | Out-Null } catch {}
    Write-Result ([ordered]@{}) 1
}
