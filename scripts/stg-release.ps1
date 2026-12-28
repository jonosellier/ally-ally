<#
.SYNOPSIS
  Bump the version of every ally-ally app, commit it, and tag the commit.
  Leaves pushing to you:  git push; git push origin v<version>

.EXAMPLE
  .\scripts\bump-version.ps1              # patch bump: 0.0.8 -> 0.0.9
  .\scripts\bump-version.ps1 -Bump minor  # 0.0.8 -> 0.1.0
  .\scripts\bump-version.ps1 -Version 1.0.0
#>
[CmdletBinding(DefaultParameterSetName = 'Bump')]
param(
	[Parameter(ParameterSetName = 'Bump')]
	[ValidateSet('major', 'minor', 'patch')]
	[string]$Bump = 'patch',

	[Parameter(ParameterSetName = 'Explicit', Mandatory = $true)]
	[ValidatePattern('^\d+\.\d+\.\d+$')]
	[string]$Version
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# --- current version (root Cargo.toml is the source of truth) -------------
$cargo = Get-Content Cargo.toml -Raw
if ($cargo -notmatch '(?m)^version = "(\d+)\.(\d+)\.(\d+)"') {
	throw 'Could not find version in Cargo.toml'
}
$cur = @([int]$Matches[1], [int]$Matches[2], [int]$Matches[3])

if (-not $Version) {
	switch ($Bump) {
		'major' { $cur = @(($cur[0] + 1), 0, 0) }
		'minor' { $cur = @($cur[0], ($cur[1] + 1), 0) }
		'patch' { $cur = @($cur[0], $cur[1], ($cur[2] + 1)) }
	}
	$Version = $cur -join '.'
}
$tag = "v$Version"

# --- sanity checks ---------------------------------------------------------
if (git tag --list $tag) { throw "Tag $tag already exists" }
$dirty = git status --porcelain
if ($dirty) {
	Write-Warning "Working tree is dirty; only version files will be committed:`n$dirty"
}

# --- bump every app --------------------------------------------------------
# path -> regex with one capture group for the version to replace
$edits = @(
	@{ Path = 'Cargo.toml'; Pattern = '(?m)^(version = ")\d+\.\d+\.\d+(")' }
	@{ Path = 'installer/Cargo.toml'; Pattern = '(?m)^(version = ")\d+\.\d+\.\d+(")' }
	@{ Path = 'installer/src/release.rs'; Pattern = '(pub const VERSION: &str = ")\d+\.\d+\.\d+(";)' }
	@{ Path = 'gamebar-widget/Package.appxmanifest'; Pattern = '(<Identity[^>]*Version=")\d+\.\d+\.\d+\.\d+(")'; Suffix = '.0' }
)

foreach ($edit in $edits) {
	$text = Get-Content $edit.Path -Raw
	$replacement = '${1}' + $Version + $edit.Suffix + '${2}'
	$new = $text -replace $edit.Pattern, $replacement
	if ($new -eq $text) { throw "No version match in $($edit.Path)" }
	# Preserve original line endings / no trailing newline changes beyond content
	[IO.File]::WriteAllText((Join-Path $root $edit.Path), $new)
	Write-Host "  $($edit.Path) -> $Version$($edit.Suffix)"
}

# --- commit + tag ----------------------------------------------------------
git add -- ($edits.Path)
git commit -m $tag
if ($LASTEXITCODE -ne 0) { throw 'git commit failed' }
git tag $tag
if ($LASTEXITCODE -ne 0) { throw 'git tag failed' }

Write-Host "`nCommitted and tagged $tag. To publish:"
Write-Host "  git push; git push origin $tag"
Write-Host "(CI builds the release assets from the tag; create the GitHub release for $tag if one does not exist yet.)"
