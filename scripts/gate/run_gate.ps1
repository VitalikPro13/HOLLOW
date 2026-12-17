# The regression gate (scripts/gate/README.md): runs each journey, judges the
# numbers with gate_verdict.py, reruns a failing journey once, writes
# summary.md. Exit 0 = PASS, 1 = FAIL.
#
#   pwsh scripts/gate/run_gate.ps1 [-Only G1,G4] [-SkipBuild] [-WriteBaseline 0.15.2]
#
# A measurement run needs the PC alone: hold both pc-build slots, then pc-fleet,
# for the whole run, build included (the command is in README.md).
param(
    # Journey IDs (G1,G3); all of scripts/gate/journeys when empty.
    [string]$Only = '',
    # Use the probe build already staged on the PC (FLEET_PC_TREE).
    [switch]$SkipBuild,
    # On PASS, store the numbers as reports/reference/gate_baselines/<version>.json.
    [string]$WriteBaseline = '',
    # Where results go; default build/gate/<UTC stamp>.
    [string]$OutDir = '',
    # Judge the first run only.
    [switch]$NoRerun,
    # Peer letters the build stages on the PC.
    [string]$BuildLetters = 'a,b,c,d,e',
    # Name the build under test when the PC tree is not this tree's HEAD.
    [string]$Commit = '',
    [string]$BuildVersion = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'lib/gate_lib.ps1')

if ($Commit) { $env:GATE_COMMIT = $Commit }
if ($BuildVersion) { $env:GATE_BUILD = $BuildVersion }
$env:GATE_COMMIT = Get-GateCommit
$env:GATE_BUILD = Get-GateBuild
if (-not $OutDir) {
    $OutDir = Join-Path $script:GateRepo ("build/gate/" + (Get-Date).ToUniversalTime().ToString('yyyyMMdd-HHmmss'))
}
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

$want = @($Only.Split(',') | ForEach-Object { $_.Trim().ToUpper() } | Where-Object { $_ })
$journeys = @(Get-ChildItem (Join-Path $PSScriptRoot 'journeys') -Filter 'g*_*.ps1' | Sort-Object Name | ForEach-Object {
        $id = ($_.BaseName -split '_')[0].ToUpper()
        if (-not $want.Count -or $want -contains $id) { [pscustomobject]@{ Id = $id; Path = $_.FullName } }
    })
$unknown = @($want | Where-Object { $_ -notin $journeys.Id })
if ($unknown.Count) { throw "no journey for $($unknown -join ', ') in scripts/gate/journeys" }
if (-not $journeys.Count) { throw 'no journeys to run' }
Write-GateLog "gate: $($journeys.Id -join ', ') on $env:GATE_COMMIT ($env:GATE_BUILD), PC tree $(Get-GatePcTree), out $OutDir"

if (-not $SkipBuild) {
    Invoke-GateBuild @($BuildLetters.Split(',') | ForEach-Object { $_.Trim() }) $OutDir
}

function Invoke-Journeys($list, [string]$runDir) {
    New-Item -ItemType Directory -Force $runDir | Out-Null
    $state = [ordered]@{}
    foreach ($j in $list) {
        $work = Join-Path $runDir $j.Id
        New-Item -ItemType Directory -Force $work | Out-Null
        Write-GateLog "journey $($j.Id) -> $work"
        $t0 = Get-Date
        & pwsh -NoProfile -File $j.Path -OutDir $work -SkipBuild *> (Join-Path $work 'journey.log')
        $code = $LASTEXITCODE
        $secs = [int]((Get-Date) - $t0).TotalSeconds
        $result = Join-Path $work "$($j.Id).json"
        $reason = ''
        if (Test-Path $result) { Copy-Item $result (Join-Path $runDir "$($j.Id).json") }
        if ($code -ne 0) {
            $reason = "exit ${code}: " + ((Get-Content (Join-Path $work 'journey.log') -Tail 3) -join ' / ')
        }
        $state[$j.Id] = [ordered]@{ exit = $code; seconds = $secs; reason = $reason }
        Write-GateLog "journey $($j.Id) exit $code in $secs s"
    }
    $state | ConvertTo-Json -Depth 4 | Set-Content -Encoding UTF8 (Join-Path $runDir 'journeys.json')
}

$verdict = Join-Path $PSScriptRoot 'gate_verdict.py'
$only = ($journeys.Id -join ',')
$run1 = Join-Path $OutDir 'run1'
Invoke-Journeys $journeys $run1

$rerunArgs = @()
if (-not $NoRerun) {
    $failing = @(& $script:GatePy -I $verdict --results $run1 --only $only --list-failing | Where-Object { $_ })
    if ($failing.Count) {
        Write-GateLog "rerun once: $($failing -join ', ')"
        $run2 = Join-Path $OutDir 'run2'
        Invoke-Journeys @($journeys | Where-Object { $_.Id -in $failing }) $run2
        $rerunArgs = @('--rerun', $run2)
    }
}
$vargs = @('--results', $run1, '--only', $only, '--out', (Join-Path $OutDir 'summary.md')) + $rerunArgs
if ($WriteBaseline) { $vargs += @('--write-baseline', $WriteBaseline) }
& $script:GatePy -I $verdict @vargs
$code = $LASTEXITCODE
Write-GateLog "gate $(if ($code -eq 0) { 'PASS' } else { 'FAIL' }); summary $(Join-Path $OutDir 'summary.md')"
exit $code
