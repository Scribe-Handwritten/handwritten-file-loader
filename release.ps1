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

# cargo and git print progress on stderr; run them through cmd so Windows PowerShell
# doesn't treat that as an error, and stop only on a real failure (non-zero exit code).
function Invoke-Native([string]$What, [string]$Command) {
    cmd /c "$Command 2>&1" | ForEach-Object { "$_" }
    if ($LASTEXITCODE) { throw "$What failed (exit code $LASTEXITCODE)." }
}

if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "Version must look like 1.2.3" }
if (git status --porcelain) { throw "You have uncommitted changes. Commit them first, then run this again." }
if ((git rev-parse --abbrev-ref HEAD) -ne 'main') { throw "Switch to the main branch first." }
if (git tag -l "v$Version") { throw "v$Version already exists. Pick a higher version." }

$toml = [IO.File]::ReadAllText("$PSScriptRoot\Cargo.toml")
$current = [regex]::Match($toml, '(?m)^version = "(.+)"').Groups[1].Value
if ([version]$Version -le [version]$current) { throw "New version $Version must be higher than the current $current." }
$toml = [regex]::Replace($toml, '(?m)^version = ".+"', "version = `"$Version`"", 1)
[IO.File]::WriteAllText("$PSScriptRoot\Cargo.toml", $toml, (New-Object Text.UTF8Encoding $false))

try {
    Invoke-Native "Build" "cargo build --release"   # also refreshes Cargo.lock
} catch {
    git checkout -- Cargo.toml Cargo.lock
    throw "Build failed; the version change was undone and nothing was committed."
}

Invoke-Native "Commit" "git add Cargo.toml Cargo.lock"
Invoke-Native "Commit" "git commit -q -m ""Release v$Version"""
$notesFile = [IO.Path]::GetTempFileName()
[IO.File]::WriteAllText($notesFile, $Notes, (New-Object Text.UTF8Encoding $false))
Invoke-Native "Tag" "git tag -a v$Version -F ""$notesFile"""
Remove-Item $notesFile
Invoke-Native "Push" "git push origin main v$Version"
Write-Host "`nPushed v$Version. Watch the build: https://github.com/Scribe-Handwritten/handwritten-file-loader/actions"
