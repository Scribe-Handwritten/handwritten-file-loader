<#
Publish a new version of Handwritten File Loader.

    .\release.ps1 0.3.0 "Fixed the drive picker. Added USB support."

Sets the version in Cargo.toml, commits, tags v0.3.0 with your notes and pushes.
GitHub then builds the exe and publishes the release (see the Actions tab).
Every running copy of the app shows an Update button within a few hours, or right away on its next start.
#>
param(
    [Parameter(Mandatory)][string]$Version,
    [Parameter(Mandatory)][string]$Notes
)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must look like 1.2.3" }
if (git status --porcelain) { throw "You have uncommitted changes. Commit them first, then run this again." }
if ((git rev-parse --abbrev-ref HEAD) -ne 'main') { throw "Switch to the main branch first." }
if (git tag -l "v$Version") { throw "v$Version already exists. Pick a higher version." }

$toml = [IO.File]::ReadAllText("$PSScriptRoot\Cargo.toml")
$current = [regex]::Match($toml, '(?m)^version = "(.+)"').Groups[1].Value
if ([version]$Version -le [version]$current) { throw "New version $Version must be higher than the current $current." }
$toml = [regex]::Replace($toml, '(?m)^version = ".+"', "version = `"$Version`"", 1)
[IO.File]::WriteAllText("$PSScriptRoot\Cargo.toml", $toml, (New-Object Text.UTF8Encoding $false))

cargo build --release          # also refreshes Cargo.lock
if ($LASTEXITCODE) { throw "Build failed; nothing was committed." }

git add Cargo.toml Cargo.lock
git commit -m "Release v$Version"
git tag -a "v$Version" -m $Notes
git push origin main "v$Version"
Write-Host "`nPushed v$Version. Watch the build: https://github.com/Scribe-Handwritten/handwritten-file-loader/actions"
