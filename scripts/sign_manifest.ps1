<#
.SYNOPSIS
    Hash, sign, upload and verify the update manifest (the last release step).

.DESCRIPTION
    The app only installs an update when (a) manifest.json.sig verifies against
    the Ed25519 key baked into rust/hollow_core/src/api/updater.rs and (b) the
    downloaded zip hashes to the sha256_<platform> field of its entry, and
    the download is capped at its size_<platform> byte count (HOL-SEC-238). This
    script produces all of them from the files ALREADY UPLOADED to the release
    folder, so they describe exactly what clients will download:

      1. hollow-manifest fill-hashes legal/manifest.json   (downloads each url_*;
         writes sha256_<platform> and size_<platform>)
      2. hollow-manifest sign        legal/manifest.json   -> legal/manifest.json.sig
      3. scp manifest.json + manifest.json.sig to the release host
      4. hollow-manifest verify --url <live manifest>       (the app's check)

    With -LocalDir it also signs the SLSA statement of what this manifest
    ships (scripts\release_provenance.py): <LocalDir>\hollow-<latest>.provenance.json
    for a release, hollow-<latest>-bN.provenance.json when the newest entry is
    quick patch N. Same key, its own domain (`feed-sign --feed provenance`, so
    the signature can never pass as a manifest or feed signature): every
    subject must hash to the files in -LocalDir, and every url_* of that entry
    must be a subject. The pair is uploaded and verified live BEFORE the
    manifest, which stays the last thing to go up.

    Run it AFTER every zip/dmg/flatpak/apk is in place and legal/manifest.json
    has its new versions[] entry. The private key path comes from
    scripts\release.local.env (MANIFEST_SIGNING_KEY); the key never enters the
    repo. Both manifest.json and manifest.json.sig ARE committed (legal/), so
    the repo carries what the host serves.

.PARAMETER SkipUpload
    Hash + sign + verify locally only (no scp).

.PARAMETER LocalDir
    Folder holding the release artifacts (e.g. installer\Output). Files found
    there by name are hashed locally instead of downloaded; anything missing is
    still downloaded from its URL. Required unless -SkipProvenance.

.PARAMETER SkipProvenance
    Sign the manifest only, when it carries a quick patch whose statement is
    already up (say a re-sign to add "critical"). Refused for a release: a
    manifest whose versions[] holds no patch of `latest` always signs one.
#>
[CmdletBinding()]
param(
    [switch]$SkipUpload,
    [string]$LocalDir = '',
    [switch]$SkipProvenance
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $repo 'legal\manifest.json'
$sig = "$manifest.sig"
$toolDir = Join-Path $repo 'rust\hollow_manifest'
$tool = Join-Path $toolDir $(if ($env:OS -eq 'Windows_NT') { 'target\release\hollow-manifest.exe' } else { 'target/release/hollow-manifest' })
$manifestUrl = 'https://anonlisten.com/hollow/releases/manifest.json'

# --- release.local.env: MANIFEST_SIGNING_KEY (+ optional RELEASE_SSH / RELEASE_DIR) ---
$envFile = Join-Path $PSScriptRoot 'release.local.env'
if (-not (Test-Path $envFile)) { throw "scripts\release.local.env not found (copy release.local.env.example)" }
$cfg = @{}
Get-Content $envFile | ForEach-Object {
    $line = $_.Trim()
    if ($line -eq '' -or $line.StartsWith('#')) { return }
    $i = $line.IndexOf('=')
    if ($i -gt 0) { $cfg[$line.Substring(0, $i).Trim()] = $line.Substring($i + 1).Trim() }
}
$keyPath = $cfg['MANIFEST_SIGNING_KEY']
if (-not $keyPath) { throw "MANIFEST_SIGNING_KEY missing in release.local.env" }
if (-not (Test-Path $keyPath)) { throw "Signing key not found: $keyPath" }
$sshTarget = if ($cfg['RELEASE_SSH']) { $cfg['RELEASE_SSH'] } else { 'hostinger' }
$remoteDir = if ($cfg['RELEASE_DIR']) { $cfg['RELEASE_DIR'] } else { '~/domains/anonlisten.com/public_html/hollow/releases' }

# --- The public key the app trusts, read from updater.rs so the two cannot drift ---
$updaterRs = Get-Content (Join-Path $repo 'rust\hollow_core\src\api\updater.rs') -Raw
$block = [regex]::Match($updaterRs, 'const MANIFEST_SIGNING_PUBKEYS[^=]*=\s*&\[[^\]]*\]').Value
$pubkeys = [regex]::Matches($block, '"([0-9a-f]{64})"') | ForEach-Object { $_.Groups[1].Value }
if (-not $pubkeys) { throw "No MANIFEST_SIGNING_PUBKEYS entry found in updater.rs" }

# --- Build the tool (fast; own tiny crate) ---
Push-Location $toolDir
try { cargo build --release | Out-Null } finally { Pop-Location }
if (-not (Test-Path $tool)) { throw "hollow-manifest did not build" }

# Refused before anything is written.
$m = Get-Content $manifest -Raw | ConvertFrom-Json
$latest = $m.latest
# The entry this signing ships: the newest quick patch of `latest`, else the release.
$patches = @($m.versions | Where-Object { $_.version -eq $latest -and $_.PSObject.Properties.Name -contains 'build' -and [int]$_.build -gt 0 } |
    Sort-Object { [int]$_.build })
if ($SkipProvenance -and $patches.Count -eq 0) {
    throw "-SkipProvenance is for a manifest that carries a quick patch; a release always signs its provenance"
}

Write-Host "[1/4] Hashing and sizing every url_* in $manifest" -ForegroundColor Cyan
$hashArgs = @('fill-hashes', $manifest)
if ($LocalDir) { $hashArgs += @('--dir', $LocalDir) }
& $tool @hashArgs
if ($LASTEXITCODE -ne 0) { throw "fill-hashes failed" }

Write-Host "[2/4] Signing" -ForegroundColor Cyan
& $tool sign $manifest --key $keyPath --out $sig
if ($LASTEXITCODE -ne 0) { throw "sign failed" }

# The signature must verify against a key the APP carries, not just the key we hold.
$ok = $false
foreach ($pk in $pubkeys) {
    & $tool verify $manifest $sig --pubkey $pk | Out-Null
    if ($LASTEXITCODE -eq 0) { $ok = $true; break }
}
if (-not $ok) { throw "manifest.json.sig does not verify against any key in updater.rs: the signing key and MANIFEST_SIGNING_PUBKEYS have drifted" }

# --- The release's SLSA statement, signed with the same key under its own name ---
$provenance = $null
if (-not $SkipProvenance) {
    if ($patches.Count -gt 0) {
        $entry = $patches[-1]; $tag = "$latest-b$([int]$entry.build)"; $buildArg = " --build $([int]$entry.build)"
    } else {
        $entry = @($m.versions | Where-Object { $_.version -eq $latest })[0]; $tag = $latest; $buildArg = ''
    }
    if (-not $LocalDir) { throw "-LocalDir is required to sign the provenance of hollow-$tag" }
    $provenance = Join-Path $LocalDir "hollow-$tag.provenance.json"
    if (-not (Test-Path -LiteralPath $provenance)) {
        throw "$provenance not found: run python scripts\release_provenance.py $latest $LocalDir$buildArg first"
    }
    $subjects = @((Get-Content -LiteralPath $provenance -Raw | ConvertFrom-Json).subject | ForEach-Object { $_.name })
    foreach ($p in $entry.PSObject.Properties) {
        if ($p.Name -like 'url_*' -and $p.Value) {
            $leaf = $p.Value.Substring($p.Value.LastIndexOf('/') + 1)
            if ($subjects -notcontains $leaf) { throw "$($p.Name) names $leaf, which $provenance does not cover: rerun release_provenance.py" }
        }
    }
    Write-Host "[2b] Signing $provenance" -ForegroundColor Cyan
    & $tool feed-sign $provenance --feed provenance --key $keyPath --artifacts $LocalDir --out "$provenance.sig"
    if ($LASTEXITCODE -ne 0) { throw "provenance feed-sign failed" }
    $provOk = $false
    foreach ($pk in $pubkeys) {
        & $tool feed-verify $provenance "$provenance.sig" --feed provenance --pubkey $pk | Out-Null
        if ($LASTEXITCODE -eq 0) { $provOk = $true; break }
    }
    if (-not $provOk) { throw "the provenance signature does not verify against any key in updater.rs" }
}

if ($SkipUpload) {
    Write-Host "[3/4] Upload skipped (-SkipUpload)" -ForegroundColor Yellow
    Write-Host "[4/4] Local pair verifies. Upload legal\manifest.json + manifest.json.sig to $remoteDir when ready." -ForegroundColor Green
    exit 0
}

if ($provenance) {
    $provName = Split-Path -Leaf $provenance
    Write-Host "[3a] Uploading $provName + .sig to ${sshTarget}:$remoteDir" -ForegroundColor Cyan
    & scp -q "$provenance.sig" "${sshTarget}:$remoteDir/$provName.sig"
    if ($LASTEXITCODE -ne 0) { throw "scp of $provName.sig failed" }
    & scp -q $provenance "${sshTarget}:$remoteDir/$provName"
    if ($LASTEXITCODE -ne 0) { throw "scp of $provName failed" }
    $provUrl = $manifestUrl.Substring(0, $manifestUrl.LastIndexOf('/') + 1) + $provName
    $provLive = $false
    foreach ($pk in $pubkeys) {
        & $tool feed-verify --url $provUrl --feed provenance --pubkey $pk
        if ($LASTEXITCODE -eq 0) { $provLive = $true; break }
    }
    if (-not $provLive) { throw "The live provenance does not verify; the manifest was NOT uploaded." }
}

Write-Host "[3/4] Uploading manifest.json + manifest.json.sig to ${sshTarget}:$remoteDir" -ForegroundColor Cyan
# Signature first, then manifest: a client that reads mid-upload sees a
# signature that fails against the old manifest and simply retries later.
& scp -q $sig "${sshTarget}:$remoteDir/manifest.json.sig"
if ($LASTEXITCODE -ne 0) { throw "scp of manifest.json.sig failed" }
& scp -q $manifest "${sshTarget}:$remoteDir/manifest.json"
if ($LASTEXITCODE -ne 0) { throw "scp of manifest.json failed" }

Write-Host "[4/4] Verifying the LIVE pair the way the app does" -ForegroundColor Cyan
$live = $false
foreach ($pk in $pubkeys) {
    & $tool verify --url $manifestUrl --pubkey $pk
    if ($LASTEXITCODE -eq 0) { $live = $true; break }
}
if (-not $live) { throw "The live manifest does not verify. Clients will refuse to update until this is fixed." }
Write-Host "Done. Commit legal/manifest.json and legal/manifest.json.sig." -ForegroundColor Green
