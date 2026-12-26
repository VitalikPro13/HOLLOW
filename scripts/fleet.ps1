# Runs SEVERAL real Hollow instances on this machine and drives all of them
# from one scenario, so peer-to-peer behaviour can be tested by watching it
# happen instead of by a human reproducing it and describing it.
#
#   powershell -File scripts\fleet.ps1 -Build            # build + stage the copies
#   powershell -File scripts\fleet.ps1 -Onboard          # make the fixture identities
#   powershell -File scripts\fleet.ps1 -Onboard -Fresh   # ... from BRAND-NEW keys
#   powershell -File scripts\fleet.ps1 -Onboard -Relay my.relay.example  # ... on a self-hosted relay
#   powershell -File scripts\fleet.ps1 -Live -Relay my.relay.example -GuardOnly   # would this run be allowed?
#   powershell -File scripts\fleet.ps1 -Live             # boot and leave them up
#   powershell -File scripts\fleet.ps1 -Scenario dm_hello -Attach   # reuse them
#   powershell -File scripts\fleet.ps1 -Stop
#   powershell -File scripts\fleet_send.ps1 -Command '[{"peer":"a","op":"look"}]'
#
# The fast loop is: `-Live` ONCE, then `-Attach` for every scenario run and
# fleet_send.ps1 for everything else. Booting costs ~13s and restores the
# fixtures, which throws away whatever state you were looking at; attaching
# costs nothing and keeps it.
#
# ## Why this is not just ui_probe.ps1 twice
#
# `flutter drive` builds into build\windows, so two concurrent drives race on
# one directory and one of them loses. Instead the probe target is built ONCE
# as a normal exe (`flutter build windows -t integration_test\ui_probe_test.dart`)
# and COPIED per instance. Two copies in two folders coexist because the native
# single-instance forwarder (app_links SendAppLinkToInstance) matches on the
# EXE PATH: different folder, no match, the second one boots normally. Same-
# folder relaunches still forward, so deep links keep working as they do today.
#
# Copying also kills the stale-cargo-DLL trap: FRB resolves its ioDirectory
# relative to the CWD, and only `flutter drive` has a CWD at the repo root.
# A copy launched from its own folder loads its own bundled DLL, like an
# install does.
#
# ## What this must not become
#
# A second multi-node harness. Two real apps plus the real relay is half a
# minute per journey and inherently timing-sensitive; it earns its keep on a
# small number of high-value journeys through the UI seam. Convergence, MLS
# epochs, revocation and anything needing five or more nodes belong in the Rust
# harness (`cargo test --lib test_harness`), where a run is seconds and
# deterministic.
#
# ## SAFETY, and it is not optional
#
# These are REAL identities on a REAL relay writing REAL CRDT ops. A fleet
# peer that joins one of your servers pollutes your data and replicates it to
# your phone. Every scenario creates its own server and deletes it again in
# `cleanup`, which runs even when the run fails.
#
# Fleet peers live on a TEST relay (-Relay or FLEET_RELAY, stamped into each
# fixture as `fleet_relay`). The production relay guard (fleet_relay_guard.ps1
# and the probe's own, integration_test/probe/probe_relay_guard.dart) refuses
# the official relay everywhere unless the run says -AllowProduction.
#
# Windows PowerShell 5.1 is what is installed here, so no pwsh-only syntax.
#
# ## The iOS Simulator backend (pwsh on the Mac mini)
#
# The same script, run with pwsh on macOS, drives iOS Simulators instead of
# exe copies: one simulator per peer named hollow-<peer>, the probe target
# (`flutter build ios --simulator -t integration_test/ui_probe_test.dart`)
# installed into each, and the SAME scenario files, send script and op
# vocabulary. What differs is only where things live: an iOS app can write
# nowhere but its own container, so the data directory and the probe output
# are inside it and build/fleet_out/<peer> is a symlink there; and
# Platform.environment is empty on iOS, so the configuration goes in as
# Documents/probe.env instead of environment variables. Simulator.app must be
# showing the devices (the script opens it): a headless simulator produces no
# frames and the probe's first pump never returns.
#
#   pwsh scripts/fleet.ps1 -Build -Peers a,b     # build once, install into both simulators
#   pwsh scripts/fleet.ps1 -Onboard -Peers a,b   # mobile welcome flow, stamp the fixtures
#   pwsh scripts/fleet.ps1 -Live -Peers a,b
#   pwsh scripts/fleet_send.ps1 -Command '[{"peer":"a","op":"look"}]'
#
# ## The Linux backend (pwsh on a Linux desktop)
#
# Bundle copies under build/fleet/<peer> (`flutter build linux --debug -t
# integration_test/ui_probe_test.dart`), fixtures and run directories under
# ~/hollow_fleet, the same scenario files and send script. Each instance runs
# on its own session bus (dbus-run-session): the runner registers a fixed
# GApplication id for hollow:// links, so on the shared bus a second copy
# would forward its command line to the first and exit. Driven over SSH, the
# graphical session's DISPLAY and XAUTHORITY must be exported first. stderr
# is kept per instance (native-stderr.log): a native death on Linux is
# written there and nowhere else.
#
#   DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority pwsh scripts/fleet.ps1 -Build -Peers a,b
#   pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b
#   pwsh scripts/fleet.ps1 -Live -Peers a,b
#
# With nobody logged in at the screen (the build VM), FLEET_LINUX_HEADLESS=1
# gives every instance its own headless GNOME Shell on Wayland instead:
#
#   FLEET_LINUX_HEADLESS=1 pwsh scripts/fleet.ps1 -Scenario friend_dm -Peers a,b
#
# ## The Android emulator backend (FLEET_BACKEND=android, pwsh on macOS/Linux)
#
# One emulator per peer (AVD hollow-<peer>, created on first use, serial
# emulator-5554 for a, 5556 for b, ...), the probe APK installed into each, the
# same scenario files and send script. The app's files live inside the
# emulator, so everything crosses through `adb run-as` (fleet_lib.ps1), and
# build/fleet_out/<peer> is a copy refreshed after each run and send. Fixtures
# live in ~/hollow_fleet/fixtures-android, apart from the simulator ones. The
# emulators stay up after -Stop; booting is the slow part.
#
#   FLEET_BACKEND=android pwsh scripts/fleet.ps1 -Build -Peers a,b
#   FLEET_BACKEND=android pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b
#   FLEET_BACKEND=android pwsh scripts/fleet_send.ps1 -Command '[{"peer":"a","op":"look"}]'
#
# ## The macOS desktop backend (FLEET_BACKEND=macos, pwsh on macOS)
#
# The desktop app on a Mac, driven the way Windows drives exe copies: the probe
# target is built once (`flutter build macos --debug -t
# integration_test/ui_probe_test.dart`) and cloned per peer to
# build/fleet/<peer>/Hollow.app (APFS clones, no extra disk). Each peer's
# binary is run directly, never through `open`, with its own HOLLOW_DATA_DIR
# (~/hollow_fleet/run-macos/<peer>) and HOME (~/hollow_fleet/home-macos/<peer>);
# fixtures live in ~/hollow_fleet/fixtures-macos. A GUI session must be logged
# in at the console (`stat -f %Su /dev/console`); a locked screen is fine.
# Stop kills only this tree's peers (and only -Peers), by pid.
#
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Build -Peers a,b
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Scenario friend_dm -Peers a,b
#   FLEET_BACKEND=macos pwsh scripts/fleet_send.ps1 -Command '[{"peer":"a","op":"look"}]'
#
# ## A mixed phone fleet (FLEET_ANDROID_PEERS, pwsh on macOS)
#
# The named peers run on Android emulators, every other peer in an iOS
# Simulator, so one scenario drives an iPhone and an Android phone together.
# Peer letters stay unique across both: build/fleet_out/<peer> is shared.
#
#   FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet.ps1 -Build -Peers a,b,c,d   # builds the app and the APK
#   FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers a,b,c,d
#   FLEET_ANDROID_PEERS=a,b pwsh scripts/fleet_send.ps1 -Command '[{"peer":"c","op":"look"}]'
#
# ## Peers on other machines (fleet_remote.ps1)
#
# -Peers may name `<platform>:<letter>` peers of another machine (windows:f from
# the Mac, macos:c from the PC); fleet.ps1 runs there through that machine's agent
# (build, onboard, boot, stop), at the same time as this machine's, and the steps
# reach them over the agent. `role=peer` hands a scenario's peer to another letter,
# its `probe-<role>` names with it, so any scenario runs on your own letters:
#
#   bash scripts/pc_sync.sh <tree>      # ship this tree to D:\dev\wt\<tree> on the PC first
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Build -Peers e,windows:f
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Onboard -Fresh -Peers e,windows:f
#   FLEET_BACKEND=macos pwsh scripts/fleet.ps1 -Scenario friend_dm -Peers a=e,b=windows:f

param(
    # A file in scripts\probe_scenarios\fleet (without .json).
    [string]$Scenario = '',
    # An explicit path to a scenario file, anywhere.
    [string]$ScenarioFile = '',
    # Which instances to boot. The scenario's own peer list wins over this.
    [string]$Peers = '',
    # Build the probe target and re-stage the per-instance copies.
    [switch]$Build,
    # Drive the welcome flow on each instance and stamp the result as the
    # fixture data directory. Run this when the fixtures need rebuilding.
    [switch]$Onboard,
    # With -Onboard: throw the OLD fixture away first, so the peers come back
    # with brand-new keys (new mnemonic, new master id, and therefore an EMPTY
    # relay mailbox). The friend journeys need that: the relay buffers a friend
    # request against inbox:{master} for three days, so a stable identity keeps
    # replaying earlier runs' requests into later ones. Meaningless on its own.
    [switch]$Fresh,
    # With -Onboard: point every peer of this run at a self-hosted relay by
    # typing it into the welcome dialog's Advanced field. A relay is chosen
    # before an identity exists and is stamped into the fixture with it, so
    # this is the only moment a fleet peer can be pointed anywhere else. Peers
    # that need DIFFERENT relays take one -Onboard call each.
    # Without -Onboard it is the relay this run expects: every peer's stamped
    # relay must match it, the proxy routes to it, and remote machines get it.
    # FLEET_RELAY stands in when it is not given.
    [string]$Relay = '',
    # Other TEST relays a peer may move to during this run (comma list; FLEET_RELAY_ALSO
    # stands in), for a journey that switches a peer between two test relays.
    [string]$RelayAlso = '',
    # Lift the production relay guard: peers may reach the OFFICIAL relay. Off
    # by default, and loud when on; UI_PROBE_ALLOW_PRODUCTION=1 means the same.
    [switch]$AllowProduction,
    # Run the production relay guard's checks for these arguments and exit,
    # before anything is built, stopped, reset or launched.
    [switch]$GuardOnly,
    # Boot the fleet and leave it listening, for driving by hand.
    [switch]$Live,
    # Use the instances that are ALREADY running instead of booting: no reboot,
    # no fixture restore, and whatever state you were looking at survives.
    [switch]$Attach,
    # Stop the fleet and exit.
    [switch]$Stop,
    # Leave the instances running when the scenario finishes.
    [switch]$Keep,
    # Keep whatever the last run left in the data directories instead of
    # restoring the fixtures. Useful for continuing an investigation.
    [switch]$ReuseData,
    # Start the -Peers from an EMPTY data directory whatever fixture exists, so
    # they come up at the welcome flow (a device about to be linked).
    [switch]$Empty,
    # With -Peers: stop and restart only those peers and leave every other
    # instance of this fleet running (a journey that adds a device midway).
    [switch]$KeepOthers,
    # Arrange the windows side by side so a human can watch.
    [bool]$Tile = $true,
    # Run every non-Android peer's relay connection through the zombie proxy
    # (tools/zombie_proxy), so net_off and net_on can cut it (fleet_lifecycle.ps1).
    [switch]$NetProxy,
    [int]$IdleMinutes = 40,
    [int]$BootTimeoutSeconds = 240,
    [int]$StepTimeoutSeconds = 180
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

$script:FleetRepo = $repoRoot
$script:FleetStageRoot = Join-Path (Join-Path $repoRoot 'build') 'fleet'
$script:FleetOutRoot = Join-Path (Join-Path $repoRoot 'build') 'fleet_out'
# `${RUN}` is unique per run, and scenarios should put it in every message they
# send. The relay's availability cache holds undelivered traffic for three days
# and the fixture identities are STABLE across runs, so a message from an
# earlier run can be delivered into a later one: a `wait_for` on a fixed string
# would then pass before the send it was supposed to be waiting for. A run tag
# in the text makes that impossible.
# `${REPO}` is the repo root with forward slashes, for fixture paths in scenarios.
$script:FleetVars = @{ RUN = (Get-Date -Format 'HHmmss'); REPO = ($repoRoot.Replace('\', '/')) }
. (Join-Path $PSScriptRoot 'fleet_lib.ps1')
if ($AllowProduction) { $script:FleetAllowProduction = $true }
$Relay = Get-FleetExpectedRelay $Relay
if ($RelayAlso) { [Environment]::SetEnvironmentVariable($script:FleetAlsoRelayEnv, $RelayAlso) }

$stageRoot   = $script:FleetStageRoot
$outRoot     = $script:FleetOutRoot
# A phone peer has no run directory: its data lives inside its simulator
# container or emulator (Get-PeerDataDir, Reset-PeerData).
$runRoot = $null
if (Test-LinuxBackend) { $runRoot = Join-Path (Get-LinuxFleetHome) 'run' }
elseif (Test-MacBackend) { $runRoot = Get-MacRunRoot }
elseif (Test-WindowsBackend) { $runRoot = Join-Path $env:TEMP 'hollow_fleet\run' }

# What -Build leaves for a peer to be staged from.
function Get-BuildOutput($peer) {
    if (Test-SimBackend $peer) { return Join-Path (Join-Path (Join-Path $repoRoot 'build') 'ios') (Join-Path 'iphonesimulator' 'Runner.app') }
    if (Test-AndroidBackend $peer) { return Join-Path $repoRoot 'build/app/outputs/flutter-apk/app-debug.apk' }
    if (Test-LinuxBackend) { return Join-Path $repoRoot 'build/linux/x64/debug/bundle' }
    if (Test-MacBackend) { return Join-Path $repoRoot 'build/macos/Build/Products/Debug/Hollow.app' }
    return Join-Path $repoRoot 'build\windows\x64\runner\Debug'
}

# Fixtures hold real Ed25519 keys, so they live outside the repo where no
# `git add -A` can reach them.

function Write-Step($message, $colour = 'Cyan') {
    Write-Host "[fleet] $message" -ForegroundColor $colour
}

# Only ever kills instances launched from build\fleet. Vitalik's real Hollow
# may well be open while a fleet run happens - it has a different exe path and
# a different data directory, so it does not conflict with anything here, and
# killing it would be a rude surprise in the middle of a conversation.
function Stop-Fleet($onlyPeers = @()) {
    # Only other machines' peers named: an empty local list would mean every
    # hollow-* simulator, emulator or instance here, other agents' too.
    if ($peersGiven -and -not $Peers) { return }
    if (Test-MacBackend) {
        # Several agents share the mini: only this tree's instances, and with
        # -Peers only those, each killed by its pid.
        $running = @(Get-MacFleetProcesses @($Peers -split '[,\s]+' | Where-Object { $_ }))
        if ($running.Count -gt 0) {
            Write-Step "stopping $($running.Count) fleet instance(s): pid $(($running | ForEach-Object { "$($_.Id) ($($_.Peer))" }) -join ', ')" 'Yellow'
            Stop-MacFleetProcesses $running
            Start-Sleep -Milliseconds 1200
        }
        return
    }
    $sim = Test-SimBackend
    $android = (Test-AndroidBackend) -or (Test-MixedFleet)
    if ($sim -or $android) {
        # Several agents share the mini's devices: with -Peers, only those peers stop.
        $only = @($Peers -split '[,\s]+' | Where-Object { $_ })
        $stopped = 0
        if ($sim) {
            foreach ($udid in Get-SimFleetUdids $only) {
                if (Get-SimAppPid $udid) {
                    & xcrun simctl terminate $udid com.anonlisten.hollow 2>&1 | Out-Null
                    $stopped++
                }
            }
        }
        if ($android) {
            foreach ($peer in Get-AndroidFleetPeers) {
                if ($only.Count -gt 0 -and $peer -notin $only) { continue }
                if (Get-AndroidAppPid $peer) {
                    Invoke-Adb $peer 'shell' "am force-stop $($script:AndroidPackage)" 2>&1 | Out-Null
                    $stopped++
                }
            }
        }
        if ($stopped -gt 0) {
            Write-Step "stopping $stopped fleet instance(s)" 'Yellow'
            if ($sim) { Start-Sleep -Milliseconds 1200 }
        }
        return
    }
    # A trailing separator, so a stage root never matches a sibling folder that
    # merely starts with the same name; -Stop -Peers narrows it to those letters.
    $sep = [System.IO.Path]::DirectorySeparatorChar
    $prefixes = @($stageRoot.TrimEnd($sep) + $sep)
    if (@($onlyPeers).Count -gt 0) { $prefixes = @($onlyPeers | ForEach-Object { (Join-Path $stageRoot $_) + $sep }) }
    $running = Get-Process -Name 'hollow' -ErrorAction SilentlyContinue |
        Where-Object {
            try { $exe = $_.Path; $exe -and @($prefixes | Where-Object { $exe.StartsWith($_, 'OrdinalIgnoreCase') }).Count -gt 0 }
            catch { $false }
        }
    if ($running) {
        Write-Step "stopping $(@($running).Count) fleet instance(s)" 'Yellow'
        $running | Stop-Process -Force
        # Waited out, not a flat sleep: a killed instance can take seconds to go,
        # and until it has, messages.db is open and a data-dir reset throws.
        $deadline = (Get-Date).AddSeconds(30)
        foreach ($proc in @($running)) {
            $left = [int]($deadline - (Get-Date)).TotalMilliseconds
            if ($left -gt 0) { try { [void]$proc.WaitForExit($left) } catch { } }
        }
        # The lock file and the SQLCipher WAL are released on exit; give the
        # handles time to drop before anything copies the directory.
        Start-Sleep -Milliseconds 1200
    }
}

# -Peers may name peers of other machines (`windows:f`, fleet_remote.ps1), run by
# fleet.ps1 on THEIR machine through its agent, and may give a scenario's peer to
# another letter (`a=e`): the steps' peer and every `probe-a` in them follow it,
# since a peer's display name is probe-<its letter>. $Peers keeps this machine's.
$peersGiven = [bool]$Peers
$roleMap = @{}
$remotePeers = @()
if ($Peers) {
    $here = @()
    foreach ($entry in @($Peers -split '[,\s]+' | Where-Object { $_ })) {
        $role = $null
        $name = $entry
        if ($entry -match '^([a-z])=(.+)$') { $role = $Matches[1]; $name = $Matches[2] }
        $name = Register-FleetPeer $name
        if ($role) { $roleMap[$role] = $name }
        if (Test-RemotePeer $name) { $remotePeers += $name } else { $here += $name }
    }
    $Peers = $here -join ','
}

# fleet.ps1 with these arguments on each remote peer's machine, each agent at once;
# Wait-RemoteFleet collects the answers.
function Start-RemoteFleet($fleetArgs) {
    $groups = @{}
    foreach ($peer in $remotePeers) {
        $remote = Get-RemotePeer $peer
        if (-not $groups.ContainsKey($remote.Agent)) { $groups[$remote.Agent] = @() }
        $groups[$remote.Agent] += $remote.Letter
    }
    $pending = @()
    foreach ($agent in $groups.Keys) {
        $all = Add-FleetRelayArgs (@($fleetArgs) + @('-IdleMinutes', "$IdleMinutes", '-Peers', ($groups[$agent] -join ','))) $Relay
        Write-Step "on $agent ($($groups[$agent] -join ',')): fleet.ps1 $($all -join ' ')"
        $pending += Send-FleetAgentRequest (New-FleetAgentRequest $agent @{ cmd = 'fleet'; args = $all })
    }
    return $pending
}
function Wait-RemoteFleet($pending, $timeoutSeconds = 900) {
    foreach ($request in @($pending)) { Complete-FleetAgentRequest $request $timeoutSeconds | Out-Null }
}

if ($Stop) {
    if ($Peers -or -not $peersGiven) { Stop-Fleet @($Peers -split '[,\s]+' | Where-Object { $_ }) }
    Stop-FleetProxy
    if ($remotePeers.Count -gt 0) { Wait-RemoteFleet (Start-RemoteFleet @('-Stop')); Stop-FleetAgents }
    Write-Step 'fleet stopped'
    exit 0
}

# -Fresh is about which identity onboarding mints, so on its own it would
# silently do nothing while the caller believed it had new keys.
if ($Fresh -and -not $Onboard) {
    throw '-Fresh only means something with -Onboard. Use: -Onboard -Fresh -Peers a,b'
}

# -Relay without -Onboard never moves a peer (the welcome dialog is the only
# moment a relay is chosen): it is the relay the run expects, which the relay
# guard holds every peer to.

# --------------------------------------------------------------------------
# Scenario
# --------------------------------------------------------------------------

$scenarioSteps = @()
$scenarioCleanup = @()
$scenarioPeers = @()

if ($ScenarioFile -or $Scenario) {
    if ($ScenarioFile) {
        if (-not (Test-Path $ScenarioFile)) { throw "scenario file not found: $ScenarioFile" }
        $path = (Resolve-Path $ScenarioFile).Path
    } else {
        $dir = Join-Path (Join-Path (Join-Path $repoRoot 'scripts') 'probe_scenarios') 'fleet'
        $path = Join-Path $dir "$Scenario.json"
        if (-not (Test-Path $path)) {
            $known = ''
            if (Test-Path $dir) {
                $known = (Get-ChildItem $dir -Filter *.json | ForEach-Object { $_.BaseName }) -join ', '
            }
            throw "unknown fleet scenario '$Scenario'. Known: $known"
        }
    }
    $parsed = Get-Content $path -Raw -Encoding UTF8 | ConvertFrom-Json
    if ($parsed -is [System.Array]) {
        $scenarioSteps = $parsed
    } else {
        $scenarioSteps = @($parsed.steps)
        if ($parsed.cleanup) { $scenarioCleanup = @($parsed.cleanup) }
        if ($parsed.peers) { $scenarioPeers = @($parsed.peers) }
    }
    # ifPresent turns "nothing to tap" into a pass: only a cleanup may say so,
    # a test step that finds nothing has failed.
    $quiet = @($scenarioSteps | Where-Object { $_.ifPresent })
    if ($quiet.Count -gt 0) {
        throw "scenario $path uses ifPresent in steps ($($quiet[0].op) $($quiet[0].target)); it belongs in cleanup only"
    }
    Write-Step "scenario $path ($($scenarioSteps.Count) steps, $($scenarioCleanup.Count) cleanup)"
}

function Convert-ScenarioRoles($value) {
    if ($null -eq $value) { return $null }
    if ($value -is [string]) {
        return [regex]::Replace($value, '(?<![A-Za-z0-9])probe-([a-z])(?![A-Za-z0-9])', {
            param($m)
            $to = $roleMap[$m.Groups[1].Value]
            if ($to) { return 'probe-' + ("$to" -split ':')[-1] }
            return $m.Value
        })
    }
    if ($value -is [System.Array]) { return , @($value | ForEach-Object { Convert-ScenarioRoles $_ }) }
    if ($value -is [System.Management.Automation.PSCustomObject]) {
        foreach ($property in $value.PSObject.Properties) {
            if ($property.Name -eq 'peer') {
                if ($roleMap.ContainsKey("$($property.Value)")) { $property.Value = $roleMap["$($property.Value)"] }
            } else {
                $property.Value = Convert-ScenarioRoles $property.Value
            }
        }
    }
    return $value
}
if ($roleMap.Count -gt 0) {
    $scenarioSteps = @($scenarioSteps | ForEach-Object { Convert-ScenarioRoles $_ })
    $scenarioCleanup = @($scenarioCleanup | ForEach-Object { Convert-ScenarioRoles $_ })
    $scenarioPeers = @($scenarioPeers | ForEach-Object { if ($roleMap.ContainsKey("$_")) { $roleMap["$_"] } else { $_ } })
    Write-Step "roles: $(($roleMap.Keys | Sort-Object | ForEach-Object { "$_=$($roleMap[$_])" }) -join ', ')"
}

# Peers: what is already up when attaching, else the scenario's own list, else
# -Peers, else what the steps mention, else a and b.
$peerList = @()
if ($Attach) {
    $peerList = Get-LivePeers
    if ($peerList.Count -eq 0) {
        throw "-Attach found no running instances. Start some with: powershell -File scripts\fleet.ps1 -Live"
    }
} elseif ($peersGiven) {
    $peerList = $Peers -split '[,\s]+' | Where-Object { $_ }
} elseif ($scenarioPeers.Count -gt 0) {
    $peerList = $scenarioPeers
} elseif ($scenarioSteps.Count -gt 0) {
    $peerList = $scenarioSteps | ForEach-Object { $_.peer } |
        Where-Object { $_ -and $_ -ne 'all' } | Select-Object -Unique
}
if ($peerList.Count -eq 0 -and -not $peersGiven) { $peerList = @('a', 'b') }
$peerList = @($peerList | Sort-Object)
# This machine's peers ($peerList) and the other machines' (each run there by its agent).
$fleetPeers = @($peerList) + @($remotePeers)
$attachNote = ''
if ($Attach) { $attachNote = ' (attached)' }
Write-Step "peers: $($fleetPeers -join ', ')$attachNote"

# --------------------------------------------------------------------------
# Build and stage
# --------------------------------------------------------------------------

function Invoke-Build {
    # A mixed fleet builds only what its peers run on.
    $sim = @($peerList | Where-Object { Test-SimBackend $_ }).Count -gt 0
    $android = @($peerList | Where-Object { Test-AndroidBackend $_ }).Count -gt 0
    if ($sim) {
        Write-Step 'building the probe target for the iOS Simulator'
        & flutter build ios --simulator --debug -t integration_test/ui_probe_test.dart
        if ($LASTEXITCODE -ne 0) { throw "flutter build failed with $LASTEXITCODE" }
    }
    if ($android) {
        if ($env:OS -eq 'Windows_NT') { throw 'the Android peers need an APK, and Windows cannot build one: OpenSSL needs a full Unix perl and make. Build it on the Mac with this same command (pwsh scripts/fleet.ps1 -Build ...) and run the Android peers there.' }
        # Only the emulators' own ABI: every extra one is another Rust build.
        $platform = if ("$([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture)" -eq 'Arm64') { 'android-arm64' } else { 'android-x64' }
        Write-Step "building the probe target as an APK ($platform)"
        & flutter build apk --debug --target-platform $platform -t integration_test/ui_probe_test.dart
        if ($LASTEXITCODE -ne 0) { throw "flutter build failed with $LASTEXITCODE" }
    }
    if ($sim -or $android) { return }
    if (Test-MacBackend) {
        Write-Step 'building the probe target as a macOS app'
        & flutter build macos --debug -t integration_test/ui_probe_test.dart
        if ($LASTEXITCODE -ne 0) { throw "flutter build failed with $LASTEXITCODE" }
        return
    }
    if (Test-LinuxBackend) {
        Write-Step 'building the probe target as a Linux bundle'
        & flutter build linux --debug -t integration_test/ui_probe_test.dart
        if ($LASTEXITCODE -ne 0) { throw "flutter build failed with $LASTEXITCODE" }
        return
    }
    Write-Step 'building the probe target as a standalone exe'
    # Plain `flutter build` picks Strawberry's cmake in a fresh tree and the native-asset hook fails.
    & powershell -NoProfile -File (Join-Path $PSScriptRoot 'flutter_win.ps1') build windows --debug -t integration_test/ui_probe_test.dart
    if ($LASTEXITCODE -ne 0) { throw "flutter build failed with $LASTEXITCODE" }
    # The CMake copies these gitignored binaries only when the tree has them and
    # merely warns otherwise, so a fresh worktree builds clean and then fails at
    # runtime (voice notes never play: regress_media, session 43).
    $out = Get-BuildOutput $peerList[0]
    if (-not (Test-Path (Join-Path $out 'ffmpeg.exe'))) {
        throw "the build has no ffmpeg.exe in $out, so voice notes cannot play and video thumbnails stay blank. Bring vendor\ffmpeg in with: powershell -File scripts\dev_cache.ps1 -SeedWorktree <this tree> -From <the main tree> (or run scripts\fetch_ffmpeg.ps1), then build again."
    }
    if (-not (Test-Path (Join-Path $out 'screen_audio_capturer.exe'))) {
        # Every fleet share keeps the dialog's default, no audio, so none fails on it today.
        $sharing = @(Get-ChildItem (Join-Path $PSScriptRoot 'probe_scenarios\fleet') -Filter *.json |
            Where-Object { Select-String -Path $_.FullName -Pattern 'Share your screen' -SimpleMatch -Quiet } |
            ForEach-Object { $_.BaseName })
        Write-Step "WARNING: the build has no screen_audio_capturer.exe in $out. A screen share with audio stays silent; scenarios that share a screen: $($sharing -join ', '). Seed it with scripts\dev_cache.ps1 -SeedWorktree." 'Yellow'
    }
}

# Whether a peer has a copy of the probe to launch: an exe folder here, an
# installed app in its simulator there.
function Test-PeerStaged($peer) {
    if (Test-SimBackend $peer) {
        $udid = Get-SimUdid $peer
        if (-not $udid) { return $false }
        Start-SimDevice $udid
        $installed = "$(& xcrun simctl get_app_container $udid com.anonlisten.hollow app 2>$null)".Trim()
        if ($LASTEXITCODE -ne 0 -or -not $installed) { return $false }
        # A simulator keeps the app installed last from ANY tree: a BEFORE run
        # once drove the AFTER build that way (Nov 22), so a stale app is
        # simply reinstalled from this tree's build.
        if (-not (Test-MacStageCurrent (Get-BuildOutput $peer) $installed $script:SimStampFiles)) {
            Write-Step "$peer's installed app differs from this tree's build" 'Yellow'
            return $false
        }
        return $true
    }
    if (Test-AndroidBackend $peer) {
        Start-AndroidDevice $peer
        return ("$(Invoke-Adb $peer 'shell' "pm path $($script:AndroidPackage)" 2>$null)" -match 'package:')
    }
    if (Test-MacBackend) {
        if (-not (Test-Path (Get-MacPeerBinary $peer))) { return $false }
        # A run without -Build would otherwise drive the copy staged before the
        # last build (session 42 lost a verdict to that). Restaging is a clone,
        # under a second, so a stale copy is simply restaged.
        if (-not (Test-MacStageCurrent (Get-BuildOutput $peer) (Get-MacPeerBundle $peer))) {
            Write-Step "$peer's staged copy differs from the last build" 'Yellow'
            return $false
        }
        $agentApp = "$(& plutil -extract LSUIElement raw (Join-Path (Get-MacPeerBundle $peer) 'Contents/Info.plist') 2>$null)".Trim()
        return $agentApp -eq 'true'
    }
    $exe =if (Test-LinuxBackend) { 'hollow' } else { 'hollow.exe' }
    return (Test-Path (Join-Path (Join-Path $stageRoot $peer) $exe))
}

function Stage-Peer($peer) {
    $buildOutput = Get-BuildOutput $peer
    if (-not (Test-Path $buildOutput)) {
        throw "no build output at $buildOutput. Run with -Build first."
    }
    if (Test-SimBackend $peer) {
        $udid = Get-SimUdid $peer -Create
        Start-SimDevice $udid
        Write-Step "installing into simulator hollow-$peer"
        & xcrun simctl install $udid $buildOutput 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "simctl install for $peer failed with $LASTEXITCODE" }
        # A fresh simulator never answers the microphone ask, so a call or voice
        # channel hangs in getUserMedia; the Android twin is adb's -g. Granted
        # here, before launch, because a grant kills a running app.
        & xcrun simctl privacy $udid grant microphone com.anonlisten.hollow 2>&1 | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "simctl privacy grant microphone for $peer failed with $LASTEXITCODE" }
        return
    }
    if (Test-AndroidBackend $peer) {
        Start-AndroidDevice $peer
        Write-Step "installing into emulator hollow-$peer"
        # -r keeps the app's data, -g grants every runtime permission up front
        # so no system prompt (notifications, microphone) ever covers the app.
        $installed = "$(Invoke-Adb $peer 'install' '-r' '-t' '-g' $buildOutput 2>&1)"
        if ($LASTEXITCODE -ne 0 -or $installed -notmatch 'Success') { throw "adb install for $peer failed: $installed" }
        return
    }
    $dest = Join-Path $stageRoot $peer
    Write-Step "staging $peer"
    if (Test-MacBackend) {
        # A bundle's files are mapped by the running copy: never replace them under it.
        $running = @(Get-MacFleetProcesses @($peer))
        if ($running.Count -gt 0) { Stop-MacFleetProcesses $running }
        $bundle = Get-MacPeerBundle $peer
        if (Test-Path $dest) { & rm -rf $dest }
        New-Item -ItemType Directory -Path $dest -Force | Out-Null
        # An APFS clone (cp -c): every peer's copy shares the build's blocks, so
        # N peers cost no disk and a restage takes under a second.
        & cp -cR $buildOutput $bundle
        if ($LASTEXITCODE -ne 0) { throw "cloning $buildOutput -> $bundle failed with $LASTEXITCODE" }
        # An agent app (LSUIElement): AppKit makes a regular app the front one as
        # it finishes launching, which takes the person's keyboard whenever the
        # system lets it (an alert or a remote-control window in front, or the
        # terminal that started it). Only this clone's Info.plist changes, so the
        # clone is signed again, ad hoc like the build.
        & plutil -replace LSUIElement -bool YES (Join-Path $bundle 'Contents/Info.plist')
        if ($LASTEXITCODE -ne 0) { throw "marking $bundle an agent app failed with $LASTEXITCODE" }
        $signed = "$(& codesign --force --sign - --preserve-metadata=entitlements,flags,runtime $bundle 2>&1)"
        if ($LASTEXITCODE -ne 0) { throw "signing $bundle again failed: $signed" }
        return
    }
    if (Test-LinuxBackend) {
        Copy-Mirror $buildOutput $dest
        return
    }
    # /MIR so a rebuild's deletions propagate, and it only copies what actually
    # changed - a restage after an incremental build is under a second. The
    # debug symbols and import libraries are ~25 MB per copy and nothing loads
    # them at runtime.
    robocopy $buildOutput $dest /MIR /MT:16 /XF *.pdb *.lib *.exp /NFL /NDL /NJH /NJS /NP | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "robocopy for $peer failed with $LASTEXITCODE" }
    $global:LASTEXITCODE = 0
    # robocopy skips a file whose size and time match, and a build served from
    # the shared Rust cache can bring back an older DLL, so prove the copy.
    foreach ($rel in 'hollow_core.dll', 'data\flutter_assets\kernel_blob.bin') {
        $src = Join-Path $buildOutput $rel
        if (-not (Test-Path $src)) { continue }
        $want = (Get-FileHash $src -Algorithm SHA256).Hash
        $got = (Get-FileHash (Join-Path $dest $rel) -Algorithm SHA256 -ErrorAction SilentlyContinue).Hash
        if ($got -ne $want) { throw "staged $rel for $peer does not match the build output" }
    }
}

# --------------------------------------------------------------------------
# The production relay guard, before anything is built, stopped, reset or
# launched (fleet_relay_guard.ps1). It judges the relay each peer will boot
# with, the run's -Relay, the proxy's upstream and the certificate each route
# presents; the probe judges again inside the app, and Wait-Ready after boot.
# --------------------------------------------------------------------------

# fleet.ps1's mode on another machine, for its own run of these checks and its boot.
function Get-RemoteModeArgs {
    if ($Onboard) {
        $modeArgs = @('-Onboard')
        if ($Fresh) { $modeArgs += '-Fresh' }
        return $modeArgs
    }
    $modeArgs = @('-Live')
    foreach ($flag in 'ReuseData', 'Empty', 'KeepOthers', 'NetProxy') {
        if ((Get-Variable $flag -ValueOnly)) { $modeArgs += "-$flag" }
    }
    return $modeArgs
}

# The relay a peer's data carries once Reset-PeerData has run, read before it runs.
function Get-PeerLaunchStamp($peer) {
    if ($Onboard -or $Empty) { return '' }
    try {
        if (Test-AndroidBackend $peer) {
            if ($ReuseData -and (Test-AndroidDeviceUp $peer)) {
                $text = "$(Invoke-AppShell $peer "cat $($script:AndroidDocs)/hollow/$($script:FleetRelayStampFile) 2>/dev/null")"
                if ($text.Trim()) { return (ConvertTo-FleetRelayHostPort $text) }
            }
        } elseif ($ReuseData) {
            $run = Get-FleetPeerDataDir $peer
            if ($run -and (Test-Path $run)) { return (Get-FleetRelayStamp $run) }
        }
    } catch { return '' }
    return (Get-FleetRelayStamp (Join-Path (Get-FixtureRoot $peer) $peer))
}

$script:PeerRelay = @{}
function Invoke-FleetRelayPreflight {
    if (Test-FleetProductionAllowed) { Write-FleetProductionBanner "this run ($(@($peerList + $remotePeers) -join ', '))" }
    if ($Relay) { Assert-FleetNotProduction "this run's relay" $Relay }
    $null = Get-FleetAlsoRelays
    foreach ($peer in $peerList) {
        $stamp = Get-PeerLaunchStamp $peer
        Assert-FleetGuardVerdict "peer $peer" (Get-FleetLaunchRelayVerdict $stamp $Relay ([bool]$Onboard) (Get-FleetAlsoRelays))
        $peerRelay = if ($Onboard) { $Relay } elseif ($stamp) { $stamp } else { $Relay }
        $script:PeerRelay[$peer] = $peerRelay
        if (-not $stamp -and -not $Onboard -and -not $Empty) {
            Write-Step "$peer's data carries no relay stamp (made before the relay guard, or never onboarded): the probe judges its relay at node start. Re-onboard with -Relay to stamp it." 'Yellow'
        }
    }
    $proxied = @()
    if ($NetProxy) { $proxied = @($peerList | Where-Object { -not (Test-AndroidBackend $_) }) }
    $script:ProxyRelay = ''
    if ($proxied.Count -gt 0) {
        $relays = @($proxied | ForEach-Object { $script:PeerRelay[$_] } | Where-Object { $_ } | Select-Object -Unique)
        if ($relays.Count -gt 1) { throw "-NetProxy routes one relay, and these peers carry $($relays -join ' and '): run them apart" }
        if ($relays.Count -eq 1) { $script:ProxyRelay = $relays[0] }
        $null = Resolve-FleetProxyUpstream $script:ProxyRelay
    }
    foreach ($relay in @($peerList | Where-Object { $proxied -notcontains $_ } | ForEach-Object { $script:PeerRelay[$_] } | Where-Object { $_ } | Select-Object -Unique)) {
        Assert-FleetTlsNotProduction 'the relay route' $relay $relay
    }
}

if (-not $Attach -and ($peerList.Count -gt 0 -or $remotePeers.Count -gt 0)) {
    Invoke-FleetRelayPreflight
    if ($GuardOnly) {
        if ($remotePeers.Count -gt 0) { Wait-RemoteFleet (Start-RemoteFleet (@(Get-RemoteModeArgs) + '-GuardOnly')) }
        Write-Step "relay guard: this run may start ($(@($peerList | ForEach-Object { "$_=$(if ($script:PeerRelay[$_]) { $script:PeerRelay[$_] } else { 'judged at node start' })" }) -join ', '))" 'Green'
        exit 0
    }
} elseif ($GuardOnly) {
    Write-Step 'relay guard: nothing to launch' 'Green'
    exit 0
}

if ($Build) {
    if ($env:FLEET_LANE -and $env:FLEET_LANE -ne '0') { throw "-Build in lane $($env:FLEET_LANE): build in lane 0, fleet_all.ps1 stages the lanes from it" }
    $remoteBuild = @()
    if ($remotePeers.Count -gt 0) { $remoteBuild = Start-RemoteFleet @('-Build') }
    if ($peerList.Count -gt 0) {
        $localStarted = Get-Date
        Stop-Fleet
        Invoke-Build
        foreach ($peer in $peerList) { Stage-Peer $peer }
        Write-Step ("this machine's build took {0:mm\:ss}" -f ((Get-Date) - $localStarted))
    }
    if ($remoteBuild.Count -gt 0) {
        $remoteStarted = Get-Date
        Wait-RemoteFleet $remoteBuild 5400
        Write-Step ("remote builds done ({0:mm\:ss} after this machine's)" -f ((Get-Date) - $remoteStarted))
    }
}

if (-not $Attach) {
    foreach ($peer in $peerList) {
        if (-not (Test-PeerStaged $peer)) {
            Write-Step "$peer is not staged yet" 'Yellow'
            Stage-Peer $peer
        }
    }
}

# --------------------------------------------------------------------------
# Data directories
# --------------------------------------------------------------------------

# Where a peer's app keeps its identity and database while it runs.
function Get-PeerDataDir($peer) {
    if (Test-SimBackend $peer) { return Get-SimDataDir (Get-SimUdid $peer) }
    return Join-Path $runRoot $peer
}

function Reset-PeerData($peer) {
    $fixture = Join-Path (Get-FixtureRoot $peer) $peer
    if ($Empty) {
        if (Test-AndroidBackend $peer) {
            Invoke-AppShell $peer "rm -rf $($script:AndroidDocs)/hollow && mkdir -p $($script:AndroidDocs)/hollow" | Out-Null
        } else {
            $run = Get-PeerDataDir $peer
            if (Test-Path $run) { Remove-Item $run -Recurse -Force }
            New-Item -ItemType Directory -Path $run -Force | Out-Null
        }
        Write-Step "$peer starting from an EMPTY data directory (-Empty)" 'Yellow'
        return
    }
    if (Test-AndroidBackend $peer) {
        $data = "$($script:AndroidDocs)/hollow"
        if ($Onboard -and $Fresh -and (Test-Path $fixture)) {
            Remove-Item $fixture -Recurse -Force
            Remove-Item "$fixture.phrase" -Force -ErrorAction SilentlyContinue
            Write-Step "$peer discarded its old fixture identity" 'Yellow'
        }
        if ($ReuseData -and -not $Onboard) {
            Write-Step "$peer reusing its last data directory"
        } elseif ($Onboard -or -not (Test-Path $fixture)) {
            Invoke-AppShell $peer "rm -rf $data && mkdir -p $data" | Out-Null
            if ($Onboard -and $Relay) { Set-AppFile $peer "$data/$($script:FleetRelayStampFile)" "$Relay`n" }
            if ($Onboard) { Write-Step "$peer starting from an empty data directory" }
            else { Write-Step "$peer has no fixture identity yet - it will onboard from scratch. Run -Onboard to stamp one." 'Yellow' }
        } else {
            Push-AppDir $peer $fixture $data
        }
        return
    }
    $run = Get-PeerDataDir $peer
    if ($Onboard) {
        # Onboarding walks the WELCOME flow, which only exists when there is no
        # identity yet. Restoring a fixture here would leave the app in the
        # shell and every onboarding step would fail looking for a screen that
        # is already behind it. So -Onboard ALREADY mints new keys every time:
        # empty data dir, welcome flow, new mnemonic, new master id.
        #
        # -Fresh drops the old fixture as well. Belt and braces (Save-Fixture
        # mirrors, so the stamp would replace it anyway), and it is what makes
        # "this run wanted a new identity" greppable rather than implied.
        if ($Fresh -and (Test-Path $fixture)) {
            Remove-Item $fixture -Recurse -Force
            Remove-Item "$fixture.phrase" -Force -ErrorAction SilentlyContinue
            Write-Step "$peer discarded its old fixture identity" 'Yellow'
        }
        if (Test-Path $run) { Remove-Item $run -Recurse -Force }
        New-Item -ItemType Directory -Path $run -Force | Out-Null
        # The relay the fixture is made on rides inside it, for every later launch's guard.
        if ($Relay) { Set-FleetRelayStamp $run $Relay }
        Write-Step "$peer starting from an empty data directory"
        return
    }
    if ($ReuseData -and (Test-Path $run)) {
        Write-Step "$peer reusing its last data directory"
        return
    }
    if (Test-Path $run) { Remove-Item $run -Recurse -Force }
    New-Item -ItemType Directory -Path $run -Force | Out-Null
    if (Test-Path $fixture) {
        Copy-Mirror $fixture $run
    } else {
        Write-Step "$peer has no fixture identity yet - it will onboard from scratch. Run -Onboard to stamp one." 'Yellow'
    }
}

function Save-Fixture($peer) {
    $fixture = Join-Path (Get-FixtureRoot $peer) $peer
    # The WAL has to be folded in before a copy, and the app does that on exit,
    # so this only ever runs after the instances are stopped.
    if (Test-AndroidBackend $peer) {
        Pull-AppDir $peer "$($script:AndroidDocs)/hollow" $fixture
    } else {
        New-Item -ItemType Directory -Path $fixture -Force | Out-Null
        Copy-Mirror (Get-PeerDataDir $peer) $fixture
    }
    # A throwaway identity's phrase, next to the fixture and never inside a data
    # directory, read back with Get-FixturePhrase.
    if ($script:phrases[$peer]) {
        [System.IO.File]::WriteAllText("$fixture.phrase", $script:phrases[$peer])
    }
    Write-Step "stamped the $peer fixture -> $fixture" 'Green'
}

# --------------------------------------------------------------------------
# Launch
# --------------------------------------------------------------------------

$script:processes = @{}
$script:LogOffsets = @{}
$script:onboardOk = $false
$script:phrases = @{}

# What the probe's relay guard is told: the relay this peer must be on, and the opt-in.
function Get-PeerGuardConfig($peer) {
    $allow = ''
    if (Test-FleetProductionAllowed) { $allow = '1' }
    return @("UI_PROBE_EXPECT_RELAY=$(Get-FleetProbeExpect "$($script:PeerRelay[$peer])")", "UI_PROBE_ALLOW_PRODUCTION=$allow")
}

function Start-Peer($peer) {
    $out = Join-Path $outRoot $peer
    if (Test-SimBackend $peer) {
        $udid = Get-SimUdid $peer
        Start-SimDevice $udid
        # Where this launch's log lines start, for the relay guard's look at them.
        $script:LogOffsets[$peer] = Get-PeerAppLogLength $peer
        $documents = Join-Path (Get-SimContainer $udid) 'Documents'
        $data = Join-Path $documents 'hollow'
        $probeOut = Join-Path $documents 'probe_out'
        New-Item -ItemType Directory -Path $data -Force | Out-Null
        Set-FleetDialGuard $data
        if (Test-Path $probeOut) { Remove-Item $probeOut -Recurse -Force }
        New-Item -ItemType Directory -Path $probeOut -Force | Out-Null
        # build/fleet_out/<peer> points into the container, so every reader of
        # an out directory keeps its usual path. rm, not Remove-Item: a symlink
        # to a directory must go as a link, never as the directory behind it.
        New-Item -ItemType Directory -Path $outRoot -Force | Out-Null
        & rm -rf $out
        & ln -sfn $probeOut $out
        # The configuration the probe reads in place of the environment.
        $config = @(
            "UI_PROBE_OUT=$probeOut",
            'UI_PROBE_MODE=live',
            "UI_PROBE_PEER=$peer",
            "UI_PROBE_IDLE_MINUTES=$IdleMinutes",
            "HOLLOW_DATA_DIR=$data"
        ) + @(Get-PeerGuardConfig $peer)
        [System.IO.File]::WriteAllText((Join-Path $documents 'probe.env'),
            (($config -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))
        $launched = "$(& xcrun simctl launch --terminate-running-process $udid com.anonlisten.hollow 2>&1)"
        if ($LASTEXITCODE -ne 0) { throw "simctl launch for $peer failed: $launched" }
        $launchedPid = 0
        if ($launched -match ':\s*(\d+)\s*$') { $launchedPid = [int]$Matches[1] }
        $script:processes[$peer] = [pscustomobject]@{ Id = $launchedPid; Udid = $udid }
        Write-Step "launched $peer (pid $launchedPid, simulator hollow-$peer) data=$data"
        return
    }
    if (Test-AndroidBackend $peer) {
        Start-AndroidDevice $peer
        Invoke-Adb $peer 'shell' "am force-stop $($script:AndroidPackage)" 2>&1 | Out-Null
        $script:LogOffsets[$peer] = Get-PeerAppLogLength $peer
        $docs = $script:AndroidDocs
        Invoke-AppShell $peer "rm -rf $docs/probe_out && mkdir -p $docs/probe_out $docs/hollow" | Out-Null
        # The push fetch node runs outside the probe, so this marker is all that guards it.
        if (Test-FleetProductionAllowed) { Invoke-AppShell $peer "rm -f $docs/hollow/$($script:FleetDialGuardFile)" | Out-Null }
        else { Set-AppFile $peer "$docs/hollow/$($script:FleetDialGuardFile)" "on`n" }
        # A real directory here, where the simulator backend leaves a symlink:
        # rm, so a link goes as a link and never takes its target with it.
        New-Item -ItemType Directory -Path $outRoot -Force | Out-Null
        & rm -rf $out
        New-Item -ItemType Directory -Path $out -Force | Out-Null
        $config = @(
            "UI_PROBE_OUT=$($script:AndroidDocsAbs)/probe_out",
            'UI_PROBE_MODE=live',
            "UI_PROBE_PEER=$peer",
            "UI_PROBE_IDLE_MINUTES=$IdleMinutes",
            "HOLLOW_DATA_DIR=$($script:AndroidDocsAbs)/hollow"
        ) + @(Get-PeerGuardConfig $peer)
        Set-AppFile $peer "$docs/probe.env" (($config -join "`n") + "`n")
        # A start right after a force-stop can be "delivered to top" of the
        # activity still being torn down, and then no process starts at all
        # (2026-10-06). -S stops the app as part of the start, the task is
        # cleared, and the start is repeated once if no process appears.
        $launchedPid = $null
        $launched = ''
        foreach ($attempt in 1..2) {
            $launched = "$(Invoke-Adb $peer 'shell' "am start -S -W --activity-clear-task -n $($script:AndroidPackage)/.MainActivity" 2>&1)"
            if ($launched -match 'Error') { throw "launching $peer failed: $launched" }
            $deadline = (Get-Date).AddSeconds(10)
            while (-not $launchedPid -and (Get-Date) -lt $deadline) {
                $launchedPid = Get-AndroidAppPid $peer
                if (-not $launchedPid) { Start-Sleep -Milliseconds 300 }
            }
            if ($launchedPid) { break }
        }
        if (-not $launchedPid) { throw "launching $peer started no process: $launched" }
        $script:processes[$peer] = [pscustomobject]@{ Id = $launchedPid; Serial = (Get-AndroidSerial $peer) }
        Write-Step "launched $peer (pid $launchedPid, emulator hollow-$peer $(Get-AndroidSerial $peer))"
        return
    }
    Wait-FleetLaunchSlot $peer
    $script:LogOffsets[$peer] = Get-PeerAppLogLength $peer
    $dest = Join-Path $stageRoot $peer
    $data = Join-Path $runRoot $peer
    New-Item -ItemType Directory -Path $data -Force | Out-Null
    Set-FleetDialGuard $data
    if (Test-Path $out) { Remove-Item $out -Recurse -Force }
    New-Item -ItemType Directory -Path $out -Force | Out-Null

    # Start-Process has no -Environment on 5.1, so the child inherits ours.
    # Set them immediately before each launch, one peer at a time.
    $env:HOLLOW_DATA_DIR = $data
    $env:UI_PROBE_OUT = $out
    $env:UI_PROBE_MODE = 'live'
    $env:UI_PROBE_PEER = $peer
    $env:UI_PROBE_IDLE_MINUTES = "$IdleMinutes"
    $env:UI_PROBE_SCENARIO_FILE = ''
    $env:UI_PROBE_STEPS = ''
    foreach ($line in Get-PeerGuardConfig $peer) {
        $kv = $line -split '=', 2
        [Environment]::SetEnvironmentVariable($kv[0], $kv[1])
    }

    if (Test-MacBackend) {
        # The binary itself, never `open` (Test-MacBackend), from a launcher
        # that carries the environment and puts stdio in files: a pipe held by
        # this process would outlive it. `-NSAppSleepDisabled YES` lands in
        # NSUserDefaults' argument domain, for this process only: an instance
        # nobody looks at must not be App Napped, or its timers and the relay
        # keepalive slow to a crawl. HOME is the peer's own: Dart reads it for
        # profiles.json, the recordings folder and Save as, which would
        # otherwise be the person's.
        $peerHome = Join-Path (Get-MacHomeRoot) $peer
        New-Item -ItemType Directory -Path $peerHome -Force | Out-Null
        $vars = [ordered]@{ HOME = $peerHome }
        foreach ($item in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'UI_PROBE_*' -or $_.Name -like 'HOLLOW_*' -or $_.Name -like 'RUST_*' })) {
            $vars[$item.Name] = $item.Value
        }
        $launcher = Join-Path $out 'launch.sh'
        $lines = @('#!/bin/sh')
        foreach ($name in $vars.Keys) { $lines += ("export {0}='{1}'" -f $name, ("$($vars[$name])" -replace "'", "'\''")) }
        $lines += ('exec "{0}" -NSAppSleepDisabled YES >"{1}" 2>"{2}" </dev/null' -f (Get-MacPeerBinary $peer),
            (Join-Path $out 'native-stdout.log'), (Join-Path $out 'native-stderr.log'))
        [System.IO.File]::WriteAllText($launcher, (($lines -join "`n") + "`n"))
        & chmod +x $launcher
        if ($env:SSH_CONNECTION -or $env:FLEET_MAC_DIRECT -eq '1') {
            $proc = Start-Process -FilePath $launcher -WorkingDirectory $dest -PassThru
        } else {
            # Started under the person's own terminal, the app is that
            # terminal's privacy client, so its microphone ask (a WebRTC
            # connection makes one) can put a dialog for the terminal in front
            # of the person. From an ssh session there is no console to ask on,
            # as on every run the PC drove.
            $self = if ($env:FLEET_MAC_SELF_SSH) { $env:FLEET_MAC_SELF_SSH } else { 'localhost' }
            $said = "$(& ssh -o BatchMode=yes -o ConnectTimeout=5 $self "nohup /bin/sh '$launcher' >/dev/null 2>&1 </dev/null &" 2>&1)"
            if ($LASTEXITCODE -ne 0) {
                throw "macOS peers start from an ssh session to this Mac, so their microphone ask never raises a dialog, and 'ssh $self' failed: $said. Once: add this Mac's own key to ~/.ssh/authorized_keys and run 'ssh $self true' to accept its host key (FLEET_MAC_SELF_SSH names another alias). FLEET_MAC_DIRECT=1 starts them directly instead, at the risk of that dialog."
            }
            $proc = $null
            $deadline = (Get-Date).AddSeconds(30)
            while (-not $proc -and (Get-Date) -lt $deadline) {
                $proc = @(Get-MacFleetProcesses @($peer)) | ForEach-Object { $_.Process } | Select-Object -First 1
                if (-not $proc) { Start-Sleep -Milliseconds 200 }
            }
            if (-not $proc) { throw "launching $peer over ssh $self started no process; see $(Join-Path $out 'native-stderr.log')" }
        }
        $script:processes[$peer] = $proc
        Write-Step "launched $peer (pid $($proc.Id)) data=$data"
        return
    }

    if (Test-LinuxBackend) {
        $headless = Test-LinuxHeadless
        if (-not $headless -and -not $env:DISPLAY) {
            throw 'DISPLAY is not set. Export the graphical session DISPLAY and XAUTHORITY before launching the fleet (for example DISPLAY=:1 XAUTHORITY=/run/user/1000/gdm/Xauthority), or set FLEET_LINUX_HEADLESS=1 on a machine with no desktop session.'
        }
        if ($headless -and -not $env:XDG_RUNTIME_DIR) {
            throw 'FLEET_LINUX_HEADLESS needs XDG_RUNTIME_DIR (an SSH login sets it): the compositor puts its Wayland socket there.'
        }
        # Own session bus per instance (Test-LinuxBackend). stdout and stderr
        # go to FILES through a launcher script, never through a pipe held by
        # this process: a native death says its last words on stderr, and a
        # pipe whose reader has exited turns every later Rust log line into
        # EPIPE (which was a panic per line until lib.rs stopped using
        # eprintln!, 2026-09-09).
        # The launcher wraps dbus-run-session, not the other way round: the bus
        # daemon inherits stdio too, and a pipe it keeps open holds every
        # caller of this script until the fleet stops.
        $launcher = Join-Path $out 'launch.sh'
        $stdoutLog = Join-Path $out 'native-stdout.log'
        $stderrLog = Join-Path $out 'native-stderr.log'
        if ($headless) {
            # One headless compositor per instance, on the instance's own bus,
            # each with its own virtual monitor: windows sharing one output
            # would cover each other, and a compositor may stop sending frame
            # callbacks to a covered surface, which freezes the probe's pump.
            # The app sees what a GNOME Wayland session gives it, WAYLAND_DISPLAY
            # plus the compositor's own Xwayland as DISPLAY, and picks X11 itself
            # (linux/runner/main.cc), as it does on every Ubuntu desktop.
            # The app runs in the background so the compositor dies with it.
            $display = "hollow-fleet-$peer"
            $inner = Join-Path $out 'launch-inner.sh'
            # Each shell gets its own config, data and cache homes: shells
            # starting together on the user's shared ones hung at startup.
            $shellHome = Join-Path $out 'compositor-home'
            foreach ($sub in 'config', 'data', 'cache') { New-Item -ItemType Directory -Path (Join-Path $shellHome $sub) -Force | Out-Null }
            # A shell whose Xwayland never answers holds the app before its
            # first frame for good (one launch in a few, three at once), so
            # the app starts only once the X server answers, on a new shell
            # if need be. A SIGTERM'd headless shell can hang on its way out,
            # and while it lives dbus-run-session keeps the bus and the next
            # launch finds this peer's Wayland socket still locked: it is
            # killed outright after five seconds.
            $template = @'
#!/bin/sh
stop_shell() {
    kill $shell 2>/dev/null
    for i in $(seq 1 50); do kill -0 $shell 2>/dev/null || break; sleep 0.1; done
    pkill -9 -P $shell 2>/dev/null
    kill -9 $shell 2>/dev/null
}
for attempt in 1 2 3; do
    XDG_CONFIG_HOME="@HOME@/config" XDG_DATA_HOME="@HOME@/data" XDG_CACHE_HOME="@HOME@/cache" \
        gnome-shell --headless --wayland --wayland-display=@DISPLAY@ --virtual-monitor 1280x800 >>"@LOG@" 2>&1 &
    shell=$!
    xw=
    for i in $(seq 1 300); do xw=$(pgrep -a -P $shell Xwayland); [ -n "$xw" ] && break; sleep 0.1; done
    DISPLAY=$(echo "$xw" | awk '{for (i = 1; i <= NF; i++) if ($i ~ /^:[0-9]+$/) { print $i; exit }}')
    XAUTHORITY=$(echo "$xw" | awk '{for (i = 1; i < NF; i++) if ($i == "-auth") { print $(i + 1); exit }}')
    export DISPLAY XAUTHORITY WAYLAND_DISPLAY=@DISPLAY@
    if [ -n "$xw" ]; then
        command -v xdpyinfo >/dev/null || break
        for i in $(seq 1 40); do timeout 2 xdpyinfo >/dev/null 2>&1 && break 2; sleep 0.5; done
    fi
    echo "headless compositor attempt $attempt: no answering Xwayland" >&2
    stop_shell
    shell=
done
[ -n "$shell" ] || exit 1
"@APP@" &
app=$!
stopping=
trap 'stopping=1; pkill -f "^@APP@" 2>/dev/null' TERM INT
wait $app
# relaunchApp's waiter starts a new copy just after this one exits (a device link,
# a profile switch), and that copy needs this compositor: it goes once no copy has
# run for 15 s.
quiet=0
while [ -z "$stopping" ] && [ $quiet -lt 30 ]; do
    if pgrep -f "^@APP@" >/dev/null; then quiet=0; else quiet=$((quiet + 1)); fi
    sleep 0.5
done
stop_shell
exit 0
'@
            $innerText = $template.Replace('@HOME@', $shellHome).Replace('@DISPLAY@', $display).
                Replace('@LOG@', (Join-Path $out 'compositor.log')).Replace('@APP@', (Join-Path $dest 'hollow'))
            [System.IO.File]::WriteAllText($inner, $innerText.Replace("`r`n", "`n"))
            & chmod +x $inner
            # The bus offers no activatable services: GNOME Shell would start a
            # desktop's worth per instance (evolution, goa, gvfs, portals), and
            # the app needs none of them with its data directory overridden.
            $busConf = Join-Path $out 'session-bus.conf'
            $standard = [System.IO.File]::ReadAllText('/usr/share/dbus-1/session.conf')
            [System.IO.File]::WriteAllText($busConf, ($standard -replace '<standard_session_servicedirs\s*/>', ''))
            $lines = @(
                '#!/bin/sh',
                'unset DISPLAY WAYLAND_DISPLAY',
                ('exec dbus-run-session --config-file="{0}" -- "{1}" >"{2}" 2>"{3}" </dev/null' -f $busConf, $inner, $stdoutLog, $stderrLog)
            )
        } else {
            $lines = @(
                '#!/bin/sh',
                ('exec dbus-run-session -- "{0}" >"{1}" 2>"{2}" </dev/null' -f (Join-Path $dest 'hollow'), $stdoutLog, $stderrLog)
            )
        }
        [System.IO.File]::WriteAllText($launcher, (($lines -join "`n") + "`n"))
        & chmod +x $launcher
        $proc = Start-Process -FilePath $launcher -WorkingDirectory $dest -PassThru
        $script:processes[$peer] = $proc
        $how = if ($headless) { 'own session bus, headless Wayland' } else { 'own session bus' }
        Write-Step "launched $peer (pid $($proc.Id), $how) data=$data"
        return
    }

    # NO -RedirectStandardOutput/-RedirectStandardError here, however much
    # they look like the right way to capture a dead instance's last words.
    # They flip Start-Process into inherit-handles mode, so every launched
    # instance keeps a duplicate of THIS script's stdout pipe and
    # `fleet.ps1 -Live | anything` never returns even though the script
    # finished. Measured: 1s launching plain, 45s (the timeout) with
    # redirection. The probe writes its own stdout.log and errors.log from
    # inside instead, which is the same information without the handle.
    $proc = Start-Process -FilePath (Join-Path $dest 'hollow.exe') `
        -WorkingDirectory $dest -PassThru
    $script:processes[$peer] = $proc
    Write-Step "launched $peer (pid $($proc.Id)) data=$data"
}

# A guard refusal stops this run's peers: a run that tried the official relay is void.
function Stop-FleetForGuard($why) {
    Write-Step "PRODUCTION RELAY GUARD: $why" 'Red'
    Stop-Fleet $stopOnly
    throw "PRODUCTION RELAY GUARD: $why"
}

# What a peer refused itself (the probe ends the process before the dial).
function Assert-PeerNotRefused($peer) {
    $mark = Get-PeerRelayGuard $peer
    if ($mark -and "$($mark.verdict)" -eq 'refused') {
        Stop-FleetForGuard "$peer refused the relay at $($mark.where) ($($mark.reason)); nothing was dialled"
    }
}

# After boot: the probe's guard is in this build, nothing it logged dialled the
# official relay, and the relay its provider holds is not the official one.
function Assert-FleetBootRelay($peers) {
    $allowed = Test-FleetProductionAllowed
    foreach ($peer in $peers) {
        $mark = Get-PeerRelayGuard $peer
        if (-not $mark) {
            if ($allowed) { Write-Step "$peer's probe has no relay guard (built before it)" 'Yellow' }
            else { Stop-FleetForGuard "$peer's probe build has no relay guard (built before it): rebuild with -Build" }
        }
        Assert-PeerNotRefused $peer
        $hits = @(Get-FleetProdConnectLines (Get-PeerAppLogSince $peer $script:LogOffsets[$peer]))
        if ($hits.Count -gt 0) {
            if ($allowed) { Write-FleetProductionBanner "$peer dialled $($hits[0])" }
            else { Stop-FleetForGuard "$peer dialled the official relay: $($hits[0])" }
        }
        $name = 'RELAY_' + $peer.ToUpper()
        $answer = Send-FleetStep $peer ([pscustomobject]@{ op = 'capture'; from = 'provider'; key = 'relayDomain'; as = $name }) 60
        if (-not $answer.ok) { Write-Step "could not read $peer's relay setting: $($answer.message)" 'Yellow'; continue }
        $why = Get-FleetProdNameReason "$($script:FleetVars[$name])"
        if ($why) {
            if ($allowed) { Write-FleetProductionBanner "$peer's relay setting ($why)" }
            else { Stop-FleetForGuard "$peer's relay setting: $why" }
        }
    }
}

function Wait-Ready($peers) {
    $deadline = (Get-Date).AddSeconds($BootTimeoutSeconds)
    $ready = @{}
    $round = 0
    while ((Get-Date) -lt $deadline -and $ready.Count -lt $peers.Count) {
        foreach ($peer in $peers) {
            if ($ready.ContainsKey($peer)) { continue }
            if (Test-PeerLive $peer) {
                $ready[$peer] = $true
                Write-Step "$peer is live" 'Green'
            } elseif (-not (Test-AndroidBackend $peer) -or $round % 10 -eq 0) {
                Assert-PeerNotRefused $peer
            }
        }
        $round++
        Start-Sleep -Milliseconds 300
    }
    $missing = $peers | Where-Object { -not $ready.ContainsKey($_) }
    if ($missing) {
        foreach ($peer in @($missing)) { Assert-PeerNotRefused $peer }
        $detail = ($missing | ForEach-Object { "--- $_ ---`n" + (Get-CrashTail $_) }) -join "`n"
        throw "these instances never reached live-ready: $($missing -join ', ').`n$detail"
    }
    Assert-FleetBootRelay $peers
}

# Windows land on top of each other otherwise, and the whole point is that a
# human can glance at the fleet and see what it is doing. Never narrower than
# 960 logical pixels: below 600 the app switches to the mobile shell, and a
# desktop scenario driving the mobile shell fails for a reason that looks like
# a bug.
function Set-FleetWindows($peers) {
    if (-not $Tile) { return }
    # Simulator.app lays its device windows out itself; on Linux the window
    # manager does, and the probe's screenshots are taken inside the app.
    if (-not (Test-WindowsBackend)) { return }
    if (-not ('HollowWin32.Native' -as [type])) {
        Add-Type -Namespace HollowWin32 -Name Native -MemberDefinition @'
[DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int t, bool repaint);
[DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);
'@ | Out-Null
    }
    $screenW = [HollowWin32.Native]::GetSystemMetrics(0)
    $screenH = [HollowWin32.Native]::GetSystemMetrics(1)
    $columns = [Math]::Max(1, [Math]::Min($peers.Count, [Math]::Floor($screenW / 960)))
    $rows = [Math]::Ceiling($peers.Count / $columns)
    $width = [Math]::Max(960, [Math]::Floor($screenW / $columns))
    $height = [Math]::Max(600, [Math]::Floor($screenH / $rows) - 40)

    for ($i = 0; $i -lt $peers.Count; $i++) {
        $proc = $script:processes[$peers[$i]]
        if (-not $proc) { $proc = Get-PeerProcess $peers[$i] }
        if (-not $proc) { continue }
        try { $proc.Refresh() } catch { continue }
        $handle = $proc.MainWindowHandle
        if ($handle -eq [IntPtr]::Zero) { continue }
        $x = ($i % $columns) * $width
        $y = [Math]::Floor($i / $columns) * ($height + 20)
        [HollowWin32.Native]::MoveWindow($handle, $x, $y, $width, $height, $true) | Out-Null
    }
}

# --------------------------------------------------------------------------
# Steps
# --------------------------------------------------------------------------

function Invoke-Steps($steps, $label, $alwaysSoft = $false) {
    $failures = 0
    $index = 0
    foreach ($step in $steps) {
        $index++
        $peer = $step.peer
        if (-not $peer) { $peer = $fleetPeers[0] }
        $targets = if ($peer -eq 'all') { $fleetPeers } else { @($peer) }
        foreach ($target in $targets) {
            if ($fleetPeers -notcontains $target) {
                throw "step $index names peer '$target', which is not in the fleet ($($fleetPeers -join ', '))"
            }
            $description = "$($step.op) $($step.target)$($step.name)"
            Write-Host ("  {0,-3} {1,-4} {2}" -f $index, $target, $description) -ForegroundColor Gray
            $answer = Send-FleetStep $target $step $StepTimeoutSeconds
            Write-FleetAnswer $target $answer
            if (-not $answer.ok) {
                $failures++
                if (-not $alwaysSoft -and -not $step.soft) {
                    Write-Step "$label stopped at step $index" 'Red'
                    return $failures
                }
            }
        }
    }
    return $failures
}

# --------------------------------------------------------------------------
# Onboarding
# --------------------------------------------------------------------------

# Fresh identities have to walk the welcome flow, and doing that on every run
# doubles the runtime and puts the flakiest UI in the app in front of every
# test. Walk it ONCE and keep the data directory as a fixture.
# The mobile shell's version of the same walk. Three things differ, each of
# which cost a run to find (2026-09-05): there is no `Connected` text anywhere,
# so the node coming up is read from the connection provider; the profile row
# in Settings is labelled by its subtitle, not "Profile"; and the Save sits in
# the Profile page's top bar, above the software keyboard. Back is a button,
# not Escape.
# The phrase is shown once and three of its words are typed back (design
# ID-1: Hollow keeps no copy). It is captured on the way, and kept beside the
# fixture, because a journey that recovers or joins with the phrase needs it.
$phraseCheckSteps = @(
    @{ op = 'capture'; from = 'phrase'; as = 'PHRASE' },
    @{ op = 'tap'; target = "text:I've written it down"; index = 0; frames = 40 },
    @{ op = 'wait_for'; target = 'text:Check your copy'; timeout_ms = 10000 },
    @{ op = 'answer_phrase'; value = '${PHRASE}' },
    @{ op = 'tap'; target = 'dialog > text:Check'; index = 0; frames = 40 },
    @{ op = 'wait_for'; gone = 'text:Check your copy'; timeout_ms = 30000 }
)

$onboardStepsMobile = @(
    # Welcome offers nothing until the Terms are agreed (Apple 1.2).
    @{ op = 'wait_for'; target = 'text:Agree and continue'; timeout_ms = 60000 },
    @{ op = 'shot'; name = 'welcome-terms'; soft = $true },
    @{ op = 'tap'; target = 'text:Agree and continue'; frames = 40 },
    @{ op = 'wait_for'; target = 'text:Create an identity'; timeout_ms = 20000 },
    @{ op = 'shot'; name = 'welcome-agreed'; soft = $true },
    @{ op = 'tap'; target = 'text:Create an identity'; frames = 60 },
    @{ op = 'wait_for'; target = 'text:Your recovery phrase'; timeout_ms = 60000 }
) + $phraseCheckSteps + @(
    @{ op = 'wait_for'; provider = 'connection'; equals = 'connected'; timeout_ms = 120000 },
    @{ op = 'tap'; target = 'semantics:Settings'; index = 0; frames = 40 },
    @{ op = 'wait_for'; target = 'text:Name, status, avatar and banner'; timeout_ms = 20000 },
    @{ op = 'tap'; target = 'text:Name, status, avatar and banner'; index = 0; frames = 40 },
    @{ op = 'wait_for'; target = 'hint:Enter a display name'; timeout_ms = 20000 },
    @{ op = 'enter_text'; target = 'hint:Enter a display name'; value = 'probe-${PEER}' },
    @{ op = 'wait_for'; target = 'text:Save'; timeout_ms = 10000 },
    @{ op = 'tap'; target = 'text:Save'; index = 0; frames = 40 },
    @{ op = 'wait'; ms = 2500 },
    @{ op = 'tap'; target = 'semantics:Back'; index = 0; frames = 40; soft = $true },
    @{ op = 'wait_for'; target = 'text:probe-${PEER}'; timeout_ms = 20000 },
    @{ op = 'tap'; target = 'semantics:Chats'; index = 0; frames = 30 },
    @{ op = 'dump'; name = 'onboarded' }
)

$onboardSteps = @(
    # Welcome offers nothing until the Terms are agreed (Apple 1.2).
    @{ op = 'wait_for'; target = 'text:Agree and continue'; timeout_ms = 60000 },
    @{ op = 'shot'; name = 'welcome-terms'; soft = $true },
    @{ op = 'tap'; target = 'text:Agree and continue'; frames = 40 },
    @{ op = 'wait_for'; target = 'text:Create an identity'; timeout_ms = 20000 },
    @{ op = 'shot'; name = 'welcome-agreed'; soft = $true },
    @{ op = 'tap'; target = 'text:Create an identity'; frames = 60 },
    # The recovery-phrase dialog is the app confirming the identity exists.
    @{ op = 'wait_for'; target = 'text:Your recovery phrase'; timeout_ms = 60000 }
) + $phraseCheckSteps + @(
    # Proof the node came up, not just the widget tree.
    @{ op = 'wait_for'; provider = 'connection'; equals = 'connected'; timeout_ms = 120000 },
    # A display name, because without one every peer, every friend row, every
    # member panel entry and every DM tab reads '12D3KooW...' and nothing in a
    # scenario can address any of them. `${PEER}` is substituted by the runner
    # from UI_PROBE_PEER, so this one list serves every instance.
    @{ op = 'tap'; target = 'semantics:Settings'; index = 0 },
    @{ op = 'wait_for'; target = 'text:Profile'; timeout_ms = 20000 },
    @{ op = 'tap'; target = 'text:Profile'; index = 0 },
    @{ op = 'wait_for'; target = 'hint:Enter a display name'; timeout_ms = 20000 },
    @{ op = 'enter_text'; target = 'hint:Enter a display name'; value = 'probe-${PEER}' },
    @{ op = 'wait_for'; target = 'text:You have unsaved profile changes'; timeout_ms = 10000 },
    @{ op = 'tap'; target = 'text:Save'; index = 0 },
    # The bar leaves at the tap and nothing on screen marks the save landing;
    # an Escape during it was lost once in 51 onboardings (session 43).
    @{ op = 'wait_for'; gone = 'text:You have unsaved profile changes'; timeout_ms = 20000 },
    @{ op = 'wait'; ms = 2500 },
    @{ op = 'key'; value = 'escape' },
    @{ op = 'wait_for'; target = 'text:probe-${PEER}'; timeout_ms = 20000 },
    @{ op = 'dump'; name = 'onboarded' }
)
if ((Test-SimBackend) -or (Test-AndroidBackend)) { $onboardSteps = $onboardStepsMobile }

# The relay is chosen BEFORE the identity is created, in the welcome dialog's
# own Advanced field, and the choice is stamped into the fixture with the keys.
if ($Relay) {
    $onboardSteps = @($onboardSteps[0]) + (Get-RelayWelcomeSteps $Relay) +
        @($onboardSteps[1..($onboardSteps.Count - 1)])
    Write-Step "onboarding onto relay $Relay" 'Yellow'
}

# --------------------------------------------------------------------------
# Run
# --------------------------------------------------------------------------

$stopOnly = @()
if ($KeepOthers) {
    if (-not $peersGiven) { throw '-KeepOthers needs -Peers: it restarts only those peers' }
    $stopOnly = $peerList
}

# The remote peers boot (or onboard) on their machines while this machine's do.
$remotePending = @()
$remoteUp = $false
# A remote -Build already booted and stopped its peers, as this machine's boot does.
$buildOnly = $Build -and -not ($Onboard -or $Live -or $Keep -or $scenarioSteps.Count -gt 0)
if ($remotePeers.Count -gt 0 -and -not $Attach -and -not $buildOnly) {
    $remotePending = Start-RemoteFleet (Get-RemoteModeArgs)
}

if (-not $Attach -and $peerList.Count -gt 0) {
    # Start-Peer hands desktop peers the guard env through this process's own; it is put
    # back however the launches end, so a same-process caller never inherits an opt-in.
    $guardEnvBefore = @{}
    foreach ($k in 'UI_PROBE_EXPECT_RELAY', 'UI_PROBE_ALLOW_PRODUCTION') { $guardEnvBefore[$k] = [Environment]::GetEnvironmentVariable($k) }
    try {
        Stop-Fleet $stopOnly
        foreach ($peer in $peerList) { Reset-PeerData $peer }
        if ($NetProxy) {
            $proxied = @($peerList | Where-Object { -not (Test-AndroidBackend $_) })
            if ($proxied.Count -gt 0) {
                $routed = @(Start-FleetProxy $proxied $script:ProxyRelay)
                foreach ($peer in $proxied) {
                    if ($routed -contains $peer) { Set-PeerRelayConnect $peer (Get-PeerDataDir $peer) }
                    else { Clear-PeerRelayConnect (Get-PeerDataDir $peer) }
                }
            }
        }
        foreach ($peer in $peerList) { Start-Peer $peer }
    } finally {
        foreach ($k in @($guardEnvBefore.Keys)) { [Environment]::SetEnvironmentVariable($k, $guardEnvBefore[$k]) }
    }
}

$exitCode = 0
$scenarioFailed = $false
try {
    if ($Attach) {
        Write-Step 'attached: no reboot, no fixture restore'
    } else {
        if ($peerList.Count -gt 0) {
            Wait-Ready $peerList
            Start-Sleep -Milliseconds 500
            Set-FleetWindows $peerList
        }
    }

    if ($Onboard) {
        Write-Step 'onboarding the fixture identities'
        foreach ($peer in $peerList) {
            Write-Step "onboarding $peer"
            $steps = $onboardSteps | ForEach-Object { [pscustomobject]($_ + @{ peer = $peer }) }
            $failures = Invoke-Steps $steps "onboarding $peer"
            if ($failures -gt 0) { throw "onboarding $peer failed" }
            $script:phrases[$peer] = $script:FleetVars['PHRASE']
        }
        $script:onboardOk = $true
    }

    if ($remotePending.Count -gt 0) {
        Wait-RemoteFleet $remotePending 1800
        $remotePending = @()
        if ($Onboard -and $scenarioSteps.Count -gt 0) { Wait-RemoteFleet (Start-RemoteFleet @('-Live')) 900 }
        $remoteUp = (-not $Onboard) -or $scenarioSteps.Count -gt 0
    }

    if ($scenarioSteps.Count -gt 0) {
        Write-Step 'running the scenario'
        # Runtime is the number that decides whether the next rung is worth
        # building, so it gets printed rather than guessed at.
        $started = Get-Date
        $failures = Invoke-Steps $scenarioSteps 'scenario'
        Write-Step ("scenario took {0:mm\:ss}" -f ((Get-Date) - $started))
        if ($scenarioCleanup.Count -gt 0) {
            # Cleanup runs whatever happened, and never stops on its own
            # failures: leaving a fleet server alive on the relay is worse than
            # a noisy log.
            Write-Step 'cleanup'
            Invoke-Steps $scenarioCleanup 'cleanup' $true | Out-Null
        }
        if ($failures -gt 0) {
            Write-Step "$failures step(s) failed" 'Red'
            $exitCode = 1
            $scenarioFailed = $true
        } else {
            Write-Step 'scenario passed' 'Green'
        }
    }
} finally {
    # Every log line this run's peers wrote, judged once more: a dial to the
    # official relay voids the run whatever its steps said.
    foreach ($peer in @($peerList | Where-Object { $script:LogOffsets.ContainsKey($_) })) {
        $hits = @(Get-FleetProdConnectLines (Get-PeerAppLogSince $peer $script:LogOffsets[$peer]))
        if ($hits.Count -gt 0) {
            Write-Step "RUN VOID: $peer dialled the official relay ($($hits[0]))" 'Red'
            if (-not (Test-FleetProductionAllowed)) { $exitCode = 1 }
        }
    }
    if ($Onboard) {
        # The fixture is the data directory AFTER a clean exit, so the WAL is
        # folded in and the lock file is gone. A half-onboarded directory is
        # worse than none: it looks like a fixture and fails every later run.
        Stop-Fleet $stopOnly
        if ($script:onboardOk) {
            foreach ($peer in $peerList) { Save-Fixture $peer }
        } else {
            Write-Step 'onboarding did not finish, so no fixture was stamped' 'Yellow'
            $exitCode = 1
        }
    } elseif ($Attach -or $Live -or $Keep -or $scenarioFailed) {
        # -Attach never stops the fleet: this invocation did not start it, and
        # killing the instances you attached to defeats the whole point of
        # attaching. A failed run is kept for the same reason - the screen
        # still shows what went wrong, and -Attach picks up from there without
        # replaying the twenty steps that worked.
        if ($scenarioFailed) { Write-Step 'left running so you can look at it' 'Yellow' }
        Write-Step "instances up (idle timeout ${IdleMinutes}m). Drive them with:" 'Cyan'
        if (-not (Test-WindowsBackend)) {
            Write-Host '  pwsh scripts/fleet_send.ps1 -Command ''[{"peer":"a","op":"look"}]'''
            Write-Host '  pwsh scripts/fleet.ps1 -Scenario <name> -Attach'
            Write-Host '  pwsh scripts/fleet.ps1 -Stop'
        } else {
            Write-Host '  powershell -File scripts\fleet_send.ps1 -Command ''[{"peer":"a","op":"look"}]'''
            Write-Host '  powershell -File scripts\fleet.ps1 -Scenario <name> -Attach'
            Write-Host '  powershell -File scripts\fleet.ps1 -Stop'
        }
    } else {
        Stop-Fleet
    }
    foreach ($peer in $peerList) {
        try { Sync-PeerOut $peer } catch { Write-Step "could not copy $peer's output off its emulator: $_" 'Yellow' }
    }
    if ($remotePeers.Count -gt 0) {
        try {
            if ($remotePending.Count -gt 0) { Wait-RemoteFleet $remotePending 1800; $remoteUp = -not $Onboard }
            if ($remoteUp -and ($Onboard -or -not ($Attach -or $Live -or $Keep -or $scenarioFailed))) {
                Wait-RemoteFleet (Start-RemoteFleet @('-Stop'))
            }
        } catch { Write-Step "remote peers: $_" 'Yellow'; $exitCode = 1 }
        Write-Step "remote peers' artifacts stay on their machines: build/fleet_out/<letter> in each agent's tree"
        Stop-FleetAgents
    }
}

Write-Step "artifacts: $(Join-Path $outRoot '<peer>') (results.jsonl, map-*.md, *.png, errors.log)"
exit $exitCode
