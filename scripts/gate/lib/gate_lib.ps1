# Shared pieces of the regression gate journeys (scripts/gate/README.md).
# Dot-source it from a journey: . (Join-Path $PSScriptRoot '../lib/gate_lib.ps1')
# Runs under PowerShell 7 on the Mac mini, driving Windows peers on the PC as
# windows:<letter> through fleet.ps1 (wiki fleet_probe "The Mac lead drives the
# Windows PC"). Peers are fresh THROWAWAY identities on the official relay.

$script:GateRepo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
$script:GateDir = Join-Path $script:GateRepo 'scripts/gate'
$script:GatePy = if ($IsWindows) { 'python' } else { 'python3' }

function Get-GateHost { if ($env:FLEET_PC_SSH) { $env:FLEET_PC_SSH } else { 'pc' } }

# The PC copy of the tree under test: FLEET_PC_TREE, else D:\dev\wt\<this folder>.
function Get-GatePcTree {
    if ($env:FLEET_PC_TREE) { return $env:FLEET_PC_TREE }
    return "D:\dev\wt\$(Split-Path -Leaf $script:GateRepo)"
}

function Get-GateRelay { if ($env:GATE_RELAY) { $env:GATE_RELAY } else { 'relay.anonlisten.com' } }

function Write-GateLog([string]$msg) { Write-Host ("[gate {0}] {1}" -f (Get-Date -Format 'HH:mm:ss'), $msg) }

function Invoke-PcCommand([string]$command) {
    $out = & ssh -o ConnectTimeout=20 -o BatchMode=yes (Get-GateHost) $command 2>&1
    return @($out | ForEach-Object { "$_".TrimEnd("`r") })
}

# fleet.ps1 from this tree, its PC half in the PC tree.
function Invoke-GateFleet([string[]]$fleetArgs, [string]$logPath) {
    $env:FLEET_BACKEND = 'macos'
    $env:FLEET_PC_TREE = Get-GatePcTree
    $all = @('-NoProfile', '-File', (Join-Path $script:GateRepo 'scripts/fleet.ps1')) + $fleetArgs +
        @('-Relay', (Get-GateRelay), '-AllowProduction')
    Push-Location $script:GateRepo
    try {
        & pwsh @all *> $logPath
        return $LASTEXITCODE
    } finally { Pop-Location }
}

# Ships this tree to the PC and builds the Windows probe for the letters.
function Invoke-GateBuild([string[]]$letters, [string]$outDir) {
    $name = Split-Path -Leaf (Get-GatePcTree)
    $env:PC_HOST = Get-GateHost
    Write-GateLog "pc_sync $name"
    & bash (Join-Path $script:GateRepo 'scripts/pc_sync.sh') $name $script:GateRepo *> (Join-Path $outDir 'pc_sync.log')
    if ($LASTEXITCODE -ne 0) { throw "pc_sync failed (see pc_sync.log)" }
    Write-GateLog "build windows:$($letters -join ',')"
    $peers = ($letters | ForEach-Object { "windows:$_" }) -join ','
    $env:FLEET_BACKEND = 'macos'
    $env:FLEET_PC_TREE = Get-GatePcTree
    Push-Location $script:GateRepo
    try {
        # No lease here: the caller holds every pc-build slot, so asking again never returns.
        & pwsh -NoProfile -File scripts/fleet.ps1 -Build -Peers $peers -Relay (Get-GateRelay) -AllowProduction *> (Join-Path $outDir 'build.log')
        if ($LASTEXITCODE -ne 0) { throw "fleet build failed (see build.log)" }
    } finally { Pop-Location }
}

# The commit and app version the journey JSON names: GATE_COMMIT/GATE_BUILD
# (run_gate.ps1 sets them), else this tree.
function Get-GateCommit {
    if ($env:GATE_COMMIT) { return $env:GATE_COMMIT }
    $sha = (& git -C $script:GateRepo rev-parse --short=9 HEAD 2>$null)
    $dirty = (& git -C $script:GateRepo status --porcelain --untracked-files=no 2>$null)
    if ($dirty) { $sha = "$sha+local" }
    return "$sha"
}

function Get-GateBuild {
    if ($env:GATE_BUILD) { return $env:GATE_BUILD }
    $line = Select-String -Path (Join-Path $script:GateRepo 'pubspec.yaml') -Pattern '^version:\s*(\S+)' | Select-Object -First 1
    if ($line) { return $line.Matches[0].Groups[1].Value }
    return '?'
}

# The scenario template with the PC's gate folder filled in and each
# {"op":"gate_hold","seconds":N} expanded into waits of at most 60 s on its peer
# (fleet.ps1 runs an "all" wait once PER PEER, and a step times out at 180 s).
# $holds overrides a hold's seconds by its "name".
function New-GateScenario([string]$template, [string]$outPath, [hashtable]$holds = @{}) {
    $pcGate = $script:GatePcHelpers
    $raw = Get-Content -Raw -Encoding UTF8 $template
    $raw = $raw.Replace('__GATE_DIR__', $pcGate.Replace('\', '\\'))
    $doc = $raw | ConvertFrom-Json
    $steps = [System.Collections.Generic.List[object]]::new()
    foreach ($s in $doc.steps) {
        if ($s.op -ne 'gate_hold') { $steps.Add($s); continue }
        $secs = [int]$s.seconds
        if ($s.name -and $holds.ContainsKey($s.name)) { $secs = [int]$holds[$s.name] }
        $left = $secs
        while ($left -gt 0) {
            $chunk = [Math]::Min($left, 60)
            $steps.Add([pscustomobject]@{ peer = $s.peer; op = 'wait'; ms = $chunk * 1000; why = "$($s.why) ($left s left)" })
            $left -= $chunk
        }
    }
    $doc.steps = $steps.ToArray()
    $doc | ConvertTo-Json -Depth 20 | Set-Content -Encoding UTF8 $outPath
}

# The gate's helpers on the PC live in ONE folder whatever tree is under test
# (an old release's tree has no scripts\gate), copied before every run.
$script:GatePcHelpers = 'D:\dev\gate\share'
$script:GateAnimMark = 'D:\dev\gate\share\anim_frames.txt'

function Copy-GateHelpersToPc {
    $h = Get-GateHost
    [void](Invoke-PcCommand "New-Item -ItemType Directory -Force '$($script:GatePcHelpers)' | Out-Null; Remove-Item -Force -ErrorAction SilentlyContinue '$($script:GateAnimMark)'")
    & scp -q -o ConnectTimeout=20 (Join-Path $script:GateDir 'anim.ps1') "${h}:$($script:GatePcHelpers.Replace('\', '/'))/anim.ps1"
    if ($LASTEXITCODE -ne 0) { throw 'could not copy anim.ps1 to the PC' }
}

# Frames the motion window drew in this run (0 = it never ran).
function Get-GateAnimFrames {
    $out = Invoke-PcCommand "if (Test-Path '$($script:GateAnimMark)') { Get-Content '$($script:GateAnimMark)' } else { 0 }"
    $n = 0
    [void][int]::TryParse(($out | Select-Object -Last 1), [ref]$n)
    return $n
}

function Get-PcLogSizes([string[]]$letters) {
    $tree = Get-GatePcTree
    $sizes = @{}
    foreach ($l in $letters) {
        $out = Invoke-PcCommand "`$p='$tree\build\fleet\$l\hollow_debug.log'; if (Test-Path `$p) { (Get-Item `$p).Length } else { 0 }"
        $n = 0L
        [void][long]::TryParse(($out | Select-Object -Last 1), [ref]$n)
        $sizes[$l] = $n
    }
    return $sizes
}

# Each peer's hollow_debug.log from the mark on, as <outDir>/<letter>.log, and
# its probe answers (outbox) and shots under <outDir>/<letter>/.
function Get-PcPeerLogs([string[]]$letters, [hashtable]$marks, [string]$outDir) {
    $tree = (Get-GatePcTree).Replace('\', '/')
    $h = Get-GateHost
    foreach ($l in $letters) {
        $full = Join-Path $outDir "$l.full.log"
        & scp -q -o ConnectTimeout=20 "${h}:$tree/build/fleet/$l/hollow_debug.log" $full 2>$null
        New-Item -ItemType Directory -Force (Join-Path $outDir $l) | Out-Null
        foreach ($f in 'outbox.jsonl', 'stdout.log', 'errors.log') {
            & scp -q -o ConnectTimeout=20 "${h}:$tree/build/fleet_out/$l/$f" (Join-Path $outDir "$l/$f") 2>$null
        }
        & scp -q -o ConnectTimeout=20 "${h}:$tree/build/fleet_out/$l/*.png" (Join-Path $outDir $l) 2>$null
        if (-not (Test-Path $full)) { continue }
        $bytes = [System.IO.File]::ReadAllBytes($full)
        $from = [long]$marks[$l]
        if ($bytes.Length -lt $from) { $from = 0 }  # the log was replaced
        $fs = [System.IO.File]::Create((Join-Path $outDir "$l.log"))
        try { $fs.Write($bytes, [int]$from, $bytes.Length - [int]$from) } finally { $fs.Close() }
        Remove-Item $full
    }
}

# Whether the PC's console desktop is locked (LogonUI runs while it is). A
# share of a locked desktop films a still lock screen: no numbers then.
function Test-PcDesktopLocked {
    $out = Invoke-PcCommand "if (Get-Process LogonUI -ErrorAction SilentlyContinue) { 'locked' } else { 'unlocked' }"
    return (($out | Select-Object -Last 1) -ne 'unlocked')
}

# Onboards fresh identities, runs the scenario, stops the peers and fetches
# their logs. Returns the scenario's exit code (0 = every step passed); 90 =
# the PC's desktop was locked before or after the run, 91 = the template's
# motion window never ran: either voids a share.
function Invoke-GateScenario([string]$template, [string[]]$letters, [string]$outDir, [hashtable]$holds = @{}) {
    if (Test-PcDesktopLocked) { Write-GateLog 'the PC desktop is locked: not measuring'; return 90 }
    Copy-GateHelpersToPc
    $peers = ($letters | ForEach-Object { "windows:$_" }) -join ','
    $roles = ($letters | ForEach-Object { "$_=windows:$_" }) -join ','
    $scenario = Join-Path $outDir 'scenario.json'
    New-GateScenario $template $scenario $holds
    $raw = Get-Content -Raw $template
    Write-GateLog "onboard fresh $peers"
    $rc = Invoke-GateFleet @('-Onboard', '-Fresh', '-Peers', $peers) (Join-Path $outDir 'onboard.log')
    if ($rc -ne 0) { Write-GateLog "onboard rc=$rc"; return 100 + $rc }
    $marks = Get-PcLogSizes $letters
    Write-GateLog "scenario $(Split-Path -Leaf $template)"
    $rc = Invoke-GateFleet @('-ScenarioFile', $scenario, '-Peers', $roles) (Join-Path $outDir 'scenario.log')
    Write-GateLog "scenario rc=$rc"
    $lockedAfter = Test-PcDesktopLocked
    [void](Invoke-GateFleet @('-Stop', '-Peers', $peers) (Join-Path $outDir 'stop.log'))
    Get-PcPeerLogs $letters $marks $outDir
    if ($lockedAfter) { Write-GateLog 'the PC desktop locked during the run: void'; return 90 }
    if ($raw.Contains('anim.ps1')) {
        $frames = Get-GateAnimFrames
        Write-GateLog "motion window frames: $frames"
        if ($frames -lt 600) { Write-GateLog 'the motion window did not run: void'; return 91 }
    }
    return $rc
}

# Parses with parse_share.py; returns @{ metrics; notes } or $null.
function Invoke-GateParser([string[]]$parserArgs) {
    $json = & $script:GatePy -I (Join-Path $script:GateDir 'parse_share.py') @parserArgs 2>&1
    $text = ($json | Out-String)
    try { return ($text | ConvertFrom-Json -AsHashtable) } catch { return @{ metrics = @{}; notes = @("parser: $text") } }
}

# The journey's <ID>.json (SEAM 1): numbers only, notes never carry ids or text.
function Write-GateResult([string]$id, [string]$title, [string]$outDir, [string]$started,
    [hashtable]$peers, $metrics, [string[]]$notes) {
    $doc = [ordered]@{
        journey     = $id
        title       = $title
        commit      = Get-GateCommit
        build       = Get-GateBuild
        started_utc = $started
        peers       = $peers
        metrics     = $metrics
        notes       = @($notes)
    }
    $doc | ConvertTo-Json -Depth 6 | Set-Content -Encoding UTF8 (Join-Path $outDir "$id.json")
}

function Get-GateStamp { (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ') }
