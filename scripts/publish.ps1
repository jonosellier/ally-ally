<#
.SYNOPSIS
  Create a GitHub release from the most recent local tag, pushing the
  branch and tag first if the tag is not on the remote yet (with a
  warning and confirmation before pushing).

  CI uploads the release assets when the tag is pushed; this script only
  creates the (initially empty) release so the assets have somewhere to go.
  Safe to run after the tag push too: it just creates the release.

.EXAMPLE
  .\scripts\release.ps1
  .\scripts\release.ps1 -Tag v0.0.9 -Notes "Fluent UI fixes"
#>
[CmdletBinding()]
param(
	[string]$Tag,
	[string]$Notes
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not (Get-Command gh -ErrorAction SilentlyContinue)) {
	throw 'gh CLI not found. Install it: winget install GitHub.cli, then gh auth login'
}

# --- pick the tag ----------------------------------------------------------
if (-not $Tag) {
	$Tag = git describe --tags --abbrev=0 2>$null
	if (-not $Tag) { throw 'No local tags found. Run scripts\bump-version.ps1 first.' }
}
if (-not (git tag --list $Tag)) { throw "Tag $Tag does not exist locally" }
$branch = git branch --show-current
Write-Host "Release tag: $Tag (branch: $branch)"

# --- push first if the remote does not have the tag ------------------------
$remoteTag = git ls-remote --tags origin "refs/tags/$Tag"
if (-not $remoteTag) {
	Write-Warning "Tag $Tag is not on origin yet. Pushing '$branch' and '$Tag' will trigger CI and publish the release build."
	$answer = Read-Host "Push branch and tag now? [y/N]"
	if ($answer -notmatch '^[yY]') {
		Write-Host 'Aborted; nothing pushed, no release created.'
		return
	}
	git push origin $branch
	if ($LASTEXITCODE -ne 0) { throw 'git push (branch) failed' }
	git push origin $Tag
	if ($LASTEXITCODE -ne 0) { throw 'git push (tag) failed' }
}
else {
	Write-Host "Tag $Tag already on origin."
}

# --- create the release ----------------------------------------------------
# PS 5.1 + ErrorActionPreference Stop turns native stderr into a
# terminating error even when redirected, so relax it for this probe.
$prevEap = $ErrorActionPreference
$ErrorActionPreference = 'Continue'
gh release view $Tag *> $null
$releaseExists = ($LASTEXITCODE -eq 0)
$ErrorActionPreference = $prevEap
if ($releaseExists) {
	Write-Host "Release $Tag already exists: $(gh release view $Tag --json url --jq .url)"
	return
}

$ghArgs = @('release', 'create', $Tag, '--title', $Tag, '--verify-tag')
if ($Notes) { $ghArgs += @('--notes', $Notes) }
else { $ghArgs += '--generate-notes' }

gh @ghArgs
if ($LASTEXITCODE -ne 0) { throw 'gh release create failed' }
Write-Host "Release created. CI will upload assets to it when the tag build finishes."
