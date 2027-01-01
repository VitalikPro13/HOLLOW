<#
.SYNOPSIS
    Fetches the unsigned F-Droid APKs of a release from GitHub and refuses any that is not
    provably this commit's. Prints the signing command for each.

.DESCRIPTION
    The APKs are built on GitHub's machines, and F-Droid publishes what Vitalii signs. So the
    way from the run to the signature has no gap a wrong file fits through: the run is a green
    one of HOLLOW's fdroid.yml on the commit checked out here, all four builds of an ABI are
    the same bytes on this machine too, GitHub's attestation names workflow and commit, and
    package, version, code and ABI are this commit's. android_sign_release.ps1 then takes no
    other file than the one with the hash printed here.

    With -Tag the run built a release that is already out with a recipe fixed since. The run is
    then still one on the commit checked out here, and all its builds name the tag's commit.

    Needs gh (logged in), the Android build-tools and a JDK. Nothing is signed.

.PARAMETER Run
    The id of the run of .github/workflows/fdroid.yml.

.PARAMETER Out
    A folder that does not exist yet, or an empty one.

.PARAMETER Tag
    The release tag the run was given, as this checkout knows it. Without it the builds have to
    be of the commit checked out here.

.PARAMETER TestRepo
    A repository to rehearse with, such as VitalikPro13/hollow-testing. Commit and attestation
    are not checked, and the files get names android_sign_release.ps1 refuses.

.PARAMETER Repo
    The checkout of the release commit (default: this script's own).

.EXAMPLE
    ./scripts/fdroid/fetch_release.ps1 51946500127 installer/Output/fdroid
#>
param(
    [Parameter(Mandatory, Position = 0)][ValidatePattern('^[0-9]+$')][string]$Run,
    [Parameter(Mandatory, Position = 1)][string]$Out,
    [ValidatePattern('^v[0-9]+\.[0-9]+\.[0-9]+(-beta)?$')][string]$Tag,
    [ValidatePattern('^[\w.-]+/[\w.-]+$')][string]$TestRepo,
    [string]$Repo
)

$ErrorActionPreference = 'Stop'
$scripts = Split-Path $PSScriptRoot -Parent
. (Join-Path $scripts 'android_signing.ps1')
if (-not $Repo) { $Repo = Split-Path $scripts -Parent }

$release = 'VitalikPro13/HOLLOW'
$workflow = '.github/workflows/fdroid.yml'
$builds = @('a', 'b', 'c', 'fdroidserver')
$github = if ($TestRepo) { $TestRepo } else { $release }
$rehearsal = $github -ne $release
if ($rehearsal) { Write-Host "REHEARSAL with $github. NOT FOR A RELEASE: commit and attestation are not checked." -ForegroundColor Red }

# gh's messages belong on the terminal, not in the answer.
function Invoke-Gh([string[]]$GhArgs) {
    $answer = & gh @GhArgs
    if ($LASTEXITCODE -ne 0) { throw "gh $($GhArgs -join ' ') failed" }
    return ($answer -join "`n")
}

if ((Test-Path -LiteralPath $Out) -and @(Get-ChildItem -LiteralPath $Out -Force).Count -gt 0) {
    throw "$Out is not empty: an older download there could pass for this one"
}

$git = Get-GitExe
$head = Invoke-AndroidTool $git @('-C', $Repo, 'rev-parse', 'HEAD')
# Untracked files are in no build; a changed tracked one means this is not the release commit.
$dirty = Invoke-AndroidTool $git @('-C', $Repo, 'status', '--porcelain', '--untracked-files=no')
if ($head.Code -ne 0 -or $dirty.Code -ne 0) { throw "no git checkout at $Repo" }
if ($dirty.Lines.Count -gt 0) { throw "$Repo has uncommitted changes: $($dirty.Lines -join ', ')" }
$commit = $head.Lines[0]
$version = Read-CommittedVersion $Repo
$source = $commit
if ($Tag) {
    $at = Invoke-AndroidTool $git @('-C', $Repo, 'rev-parse', '--verify', '--quiet', "refs/tags/$Tag^{commit}")
    if ($at.Code -ne 0) { throw "this checkout has no tag $Tag" }
    $source = $at.Lines[0]
    # android_sign_release.ps1 holds the APK to the version of this checkout.
    $tagged = Read-CommittedVersion $Repo $source
    if ($tagged.Name -cne $version.Name -or $tagged.Build -ne $version.Build) { throw "$Tag is $($tagged.Name)+$($tagged.Build), this checkout is $($version.Name)+$($version.Build)" }
}

$info = Invoke-Gh @('api', "repos/$github/actions/runs/$Run") | ConvertFrom-Json
if ($info.repository.full_name -ne $github -or $info.head_repository.full_name -ne $github) { throw "run $Run built the code of $($info.head_repository.full_name), not of $github" }
if (($info.path -split '@')[0] -cne $workflow) { throw "run $Run is one of $($info.path), not of $workflow" }
if ($info.status -cne 'completed' -or $info.conclusion -cne 'success') { throw "run $Run is '$($info.status)', '$($info.conclusion)': only a green run is signed" }
if ($rehearsal) { Write-Host "Run $Run built $($info.head_sha) of $github" }
elseif ($info.head_sha -cne $commit) { throw "run $Run built $($info.head_sha), this checkout stands on $commit" }

$null = Initialize-AndroidSigningTools $Repo
$copies = Join-Path $Out 'copies'
New-Item -ItemType Directory -Force $copies | Out-Null
try {
    $null = Invoke-Gh @('run', 'download', $Run, '-R', $github, '-p', 'apk-*', '-D', $copies)

    $folders = @(Get-ChildItem -LiteralPath $copies -Force | ForEach-Object { $_.Name } | Sort-Object)
    $abis = @($script:FdroidAbiDigit.Keys)
    # A test run may have built arm64 alone.
    if ($rehearsal) { $abis = @($abis | Where-Object { $folders -contains "apk-$_-a" }) }
    $want = @(foreach ($abi in $abis) { foreach ($b in $builds) { "apk-$abi-$b" } }) | Sort-Object
    if ($abis.Count -eq 0 -or ($folders -join ' ') -cne ($want -join ' ')) { throw "run $Run holds the builds [$($folders -join ' ')], expected [$($want -join ' ')]" }

    $good = @()
    foreach ($abi in $abis) {
        $files = @(foreach ($b in $builds) {
                $apk = @(Get-ChildItem -LiteralPath (Join-Path $copies "apk-$abi-$b") -Recurse -Force -File -Filter '*.apk')
                if ($apk.Count -ne 1) { throw "apk-$abi-$b holds $($apk.Count) APKs, not one" }
                # What was built, where the run and the attestation only name the recipe's commit.
                $says = @(Get-ChildItem -LiteralPath (Join-Path $copies "apk-$abi-$b") -Recurse -Force -File -Filter '*.txt' |
                        Get-Content | Where-Object { $_ -cmatch '^commit [0-9a-f]+$' })
                if (-not $rehearsal -and ($says.Count -ne 1 -or $says[0] -cne "commit $source")) { throw "apk-$abi-$b says [$($says -join '; ')], expected the source $source" }
                $apk[0].FullName
            })
        $hashes = @($files | ForEach-Object { (Get-FileHash -LiteralPath $_ -Algorithm SHA256).Hash.ToLowerInvariant() })
        if (@($hashes | Sort-Object -Unique).Count -ne 1) { throw "the builds of $abi differ ($($builds -join ', ')): $($hashes -join ', ')" }
        $id = Assert-FdroidApk $Repo $files[0] $abi
        if (-not $rehearsal) {
            $null = Invoke-Gh @('attestation', 'verify', $files[0], '-R', $github, '--signer-workflow', "$github/$workflow",
                '--source-digest', $commit, '--deny-self-hosted-runners')
        }
        $good += @{ File = $files[0]; Name = "hollow-$($version.Name)-fdroid-$abi-android-unsigned.apk"; Hash = $hashes[0]; Id = $id }
    }

    # Only now, with every ABI proven, does a file get the name the signing script takes.
    foreach ($g in $good) {
        $g.Path = Join-Path $Out $(if ($rehearsal) { "TEST-$($g.Name)" } else { $g.Name })
        Move-Item -LiteralPath $g.File -Destination $g.Path
    }
} finally { Remove-Item -LiteralPath $copies -Recurse -Force }
foreach ($g in $good) { Write-Host "$($g.Hash)  $($g.Id)" }
if ($rehearsal) {
    Write-Host "REHEARSAL with $github. NOT FOR A RELEASE." -ForegroundColor Red
    exit 0
}
Write-Host "Run $Run, commit $commit, source $(if ($Tag) { "$Tag " })${source}: $($builds.Count) equal builds per ABI, attested. In your own terminal:" -ForegroundColor Green
foreach ($g in $good) { Write-Host "pwsh scripts/android_sign_release.ps1 '$($g.Path)' -Sha256 $($g.Hash)" }
