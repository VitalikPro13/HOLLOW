# Gate journey G2: the G1 share with a late viewer (c joins the room and watches
# after the "late" hold) and a returning viewer (b stops watching and watches
# again). Writes <OutDir>/G2.json (scripts/gate/README.md).
param(
    [Parameter(Mandatory)][string]$OutDir,
    [switch]$SkipBuild,
    # How long the share runs before c arrives.
    [int]$LateSeconds = 120
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot '../lib/gate_lib.ps1')
$JID = 'G2'
$TITLE = 'Late and returning viewer of a voice room share'
$PEERS = @{ a = 'win'; b = 'win'; c = 'win' }

New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$letters = @('a', 'b', 'c')
$started = Get-GateStamp
if (-not $SkipBuild) { Invoke-GateBuild $letters $OutDir }

$template = Join-Path $script:GateRepo 'scripts/probe_scenarios/fleet/gate_g2_share_rejoin.json'
$rc = Invoke-GateScenario $template $letters $OutDir @{ late = $LateSeconds }
$notes = @()
if ($rc -in 90, 91) {
    $why = if ($rc -eq 90) { 'the PC desktop was locked: a share of it measures nothing' } else { 'the motion window never ran: a still screen measures nothing' }
    Write-GateResult $JID $TITLE $OutDir $started $PEERS @{} @($why)
    Write-GateLog "${JID}: not measured ($why)"; exit 3
}
if ($rc -ne 0) { $notes += "scenario rc=$rc (see scenario.log); numbers are what the logs hold" }

$parsed = Invoke-GateParser @('rejoin', '--late', (Join-Path $OutDir 'c.log'), '--rewatch', (Join-Path $OutDir 'b.log'))
$metrics = $parsed.metrics
$notes += @($parsed.notes)

Write-GateResult $JID $TITLE $OutDir $started $PEERS $metrics $notes
if (-not $metrics -or $metrics.Count -eq 0) { Write-GateLog "${JID}: no numbers"; exit 1 }
Write-GateLog "${JID}: $($metrics.Count) numbers"
exit 0
