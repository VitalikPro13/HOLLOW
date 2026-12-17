# Gate journey G3: DM call screen share, 1080p60, Windows to Windows.
# Writes <OutDir>/G3.json (scripts/gate/README.md).
param(
    [Parameter(Mandatory)][string]$OutDir,
    [switch]$SkipBuild,
    # How long b watches; the first 10 s and the last window are not judged.
    [int]$ShareSeconds = 180
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../lib/gate_lib.ps1')
$JID = 'G3'
$TITLE = 'DM call screen share 1080p60'
$PEERS = @{ a = 'win'; b = 'win' }

New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$letters = @('a', 'b')
$started = Get-GateStamp
if (-not $SkipBuild) { Invoke-GateBuild $letters $OutDir }

$template = Join-Path $script:GateRepo 'scripts/probe_scenarios/fleet/gate_g3_share_dm.json'
$rc = Invoke-GateScenario $template $letters $OutDir @{ share = $ShareSeconds }
$notes = @()
if ($rc -in 90, 91) {
    $why = if ($rc -eq 90) { 'the PC desktop was locked: a share of it measures nothing' } else { 'the motion window never ran: a still screen measures nothing' }
    Write-GateResult $JID $TITLE $OutDir $started $PEERS @{} @($why)
    Write-GateLog "${JID}: not measured ($why)"; exit 3
}
if ($rc -ne 0) { $notes += "scenario rc=$rc (see scenario.log); numbers are what the logs hold" }

$parsed = Invoke-GateParser @('share', '--sender', (Join-Path $OutDir 'a.log'), '--viewer', (Join-Path $OutDir 'b.log'))
$metrics = $parsed.metrics
$notes += @($parsed.notes)

Write-GateResult $JID $TITLE $OutDir $started $PEERS $metrics $notes
if (-not $metrics -or $metrics.Count -eq 0) { Write-GateLog "${JID}: no numbers"; exit 1 }
Write-GateLog "${JID}: $($metrics.Count) numbers"
exit 0
