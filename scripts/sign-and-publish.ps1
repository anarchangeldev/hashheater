<#
.SYNOPSIS
  Sign the updater bundles of a HashHeater release and publish latest.json.
  Runs on the maintainer PC that holds the updater key. See docs/RELEASING.md.

.DESCRIPTION
  1. Downloads the updater bundles present in the GitHub release
     (*-setup.exe, *_universal.app.tar.gz, *.AppImage) and their .sig files.
  2. Checks each bundle's SHA-256 against -Sha256 (the values printed by the
     machine that built it). A bundle without a .sig is signed only if its
     SHA-256 was given and matches: nothing unverified gets signed.
  3. Verifies every signature against the public key the app ships with,
     bound to the release's version.
  4. Uploads the new .sig files and a fresh latest.json listing only the
     platforms present (windows-x86_64, darwin-aarch64 + darwin-x86_64 from
     the universal bundle, linux-x86_64).
  5. With -NotesFile, checks the notes (no italics, a "## Cesky" section with a caron on the C)
     and sets them as the release notes. Without it, checks the existing
     notes and warns.

  -DryRun does everything except changing the release. -From uses files in
  a local folder instead of downloading (for testing; implies no upload
  unless -DryRun is left out and the release exists).

.EXAMPLE
  .\scripts\sign-and-publish.ps1 -Tag v0.2.2 -Sha256 @{ 'HashHeater_universal.app.tar.gz' = '<sha from the Mac>' } -DryRun
  .\scripts\sign-and-publish.ps1 -Tag v0.2.2 -Sha256 @{ 'HashHeater_universal.app.tar.gz' = '<sha from the Mac>' } -NotesFile notes.md
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][ValidatePattern('^v\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$')][string]$Tag,
  [hashtable]$Sha256 = @{},
  [string]$NotesFile,
  [string]$KeyFile = (Join-Path $env:USERPROFILE '.tauri\hashheater-updater.key'),
  [string]$From,
  [string]$GitHubRepo = 'anarchangeldev/hashheater',
  [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-Native {
  param([string]$Exe, [string[]]$Arguments)
  & $Exe @Arguments
  if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments[0]) $($Arguments[1]) failed with exit code $LASTEXITCODE" }
}
function Write-Step([string]$Text) { Write-Host "`n==> $Text" -ForegroundColor Cyan }

function Test-ReleaseNotes([string]$Text) {
  # Returns a list of problems: the house style is no italics and a Czech section.
  $problems = @()
  # [char]0x010C is C with caron: this file stays ASCII for Windows PowerShell 5.1.
  $czech = '## ' + [char]0x010C + 'esky'
  if ($Text -notmatch ('(?m)^' + [regex]::Escape($czech) + '\s*$')) { $problems += "no '$czech' section" }
  $plain = [regex]::Replace($Text, '```[\s\S]*?```', '')
  $plain = [regex]::Replace($plain, '`[^`\n]*`', '')
  $plain = [regex]::Replace($plain, 'https?://\S+', '')
  $plain = $plain.Replace('**', '').Replace('__', '')
  $italic = '(?<![\w*])\*(?![\s*])[^*\n]+?(?<![\s*])\*(?![\w*])|(?<![\w_])_(?![\s_])[^_\n]+?(?<![\s_])_(?![\w_])'
  foreach ($m in [regex]::Matches($plain, $italic)) { $problems += "italics: $($m.Value)" }
  return , $problems
}

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Tools = Join-Path $Repo 'scripts\release-tools.mjs'
$Conf = Join-Path $Repo 'crates\gui\tauri.conf.json'
$Version = $Tag.Substring(1)
$BaseUrl = "https://github.com/$GitHubRepo/releases/download/$Tag/"
$bundlePatterns = @('*-setup.exe', '*_universal.app.tar.gz', '*.AppImage')

# The signing CLI: this checkout's ui/node_modules, else the one build-windows.ps1 installed.
$tauriCli = @((Join-Path $Repo 'ui\node_modules\@tauri-apps\cli\tauri.js'), "$Repo-build\ui\node_modules\@tauri-apps\cli\tauri.js") |
  Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $tauriCli) { throw 'Run npm ci in ui\ first (the Tauri CLI signs the bundles)' }
$env:TAURI_CLI_JS = $tauriCli

# ---------------------------------------------------------------- files
$Work = Join-Path ([IO.Path]::GetTempPath()) ("hashheater-publish-$Tag-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory $Work | Out-Null
Write-Host "Working in $Work"

$release = $null
if ($From) {
  Write-Step "Bundles from $From"
  $names = Get-ChildItem $From -File | ForEach-Object Name
  foreach ($n in $names) {
    if (($bundlePatterns | Where-Object { $n -like $_ }) -or ($n -like '*.sig')) { Copy-Item (Join-Path $From $n) $Work }
  }
} else {
  Write-Step "Release $Tag on GitHub"
  # gh prints UTF-8; Windows PowerShell would decode it with the console code page.
  $prevEncoding = [Console]::OutputEncoding
  [Console]::OutputEncoding = [Text.Encoding]::UTF8
  try { $json = & gh release view $Tag --repo $GitHubRepo --json 'assets,body,isDraft,url' } finally { [Console]::OutputEncoding = $prevEncoding }
  if ($LASTEXITCODE -ne 0) { throw "Release $Tag not found" }
  $release = $json | Out-String | ConvertFrom-Json
  Write-Host "  $($release.url)"
  $names = @($release.assets | ForEach-Object name)
  foreach ($n in $names) {
    $isBundle = [bool]($bundlePatterns | Where-Object { $n -like $_ })
    $isBundleSig = $n -like '*.sig' -and $names -contains $n.Substring(0, $n.Length - 4)
    if ($isBundle -or $isBundleSig) {
      Write-Host "  downloading $n"
      Invoke-Native gh @('release', 'download', $Tag, '--repo', $GitHubRepo, '--dir', $Work, '--pattern', $n)
    }
  }
}

$bundles = @(Get-ChildItem $Work -File | Where-Object { $name = $_.Name; [bool]($bundlePatterns | Where-Object { $name -like $_ }) })
if ($bundles.Count -eq 0) { throw 'No updater bundles in the release' }
foreach ($k in $Sha256.Keys) {
  if (-not ($bundles | Where-Object Name -eq $k)) { throw "-Sha256 names $k, which is not an updater bundle of this release" }
}

# ---------------------------------------------------------------- check + sign
Write-Step 'SHA-256 and signatures'
$newSigs = @()
foreach ($b in $bundles) {
  $actual = (Get-FileHash -Algorithm SHA256 $b.FullName).Hash.ToLowerInvariant()
  $expected = if ($Sha256.ContainsKey($b.Name)) { ([string]$Sha256[$b.Name]).Trim().ToLowerInvariant() } else { $null }
  $hasSig = Test-Path "$($b.FullName).sig"
  if ($expected) {
    if ($actual -ne $expected) { throw "SHA-256 of $($b.Name) is $actual, expected ${expected}: do not sign it" }
    Write-Host "  $($b.Name): SHA-256 matches"
  } elseif (-not $hasSig) {
    throw "$($b.Name) has no .sig and no expected SHA-256: pass -Sha256 @{ '$($b.Name)' = '<sha from the build machine>' }"
  } else {
    Write-Host "  $($b.Name): already signed (SHA-256 $actual)"
  }
  if (-not $hasSig) {
    if (-not (Test-Path $KeyFile)) { throw "Signing key not found: $KeyFile" }
    Invoke-Native node @($Tools, 'sign', $KeyFile, $Version, $b.FullName)
    $newSigs += "$($b.FullName).sig"
  }
}
Invoke-Native node (@($Tools, 'verify', '--conf', $Conf, '--version', $Version) + ($bundles | ForEach-Object FullName))

# ---------------------------------------------------------------- latest.json
Write-Step 'latest.json'
$latest = Join-Path $Work 'latest.json'
Invoke-Native node @($Tools, 'latest-json', '--tag', $Tag, '--base-url', $BaseUrl, '--out', $latest, $Work)
Get-Content $latest | ForEach-Object { if ($_ -notmatch '"signature"') { Write-Host "  $_" } }

# ---------------------------------------------------------------- notes
Write-Step 'Release notes'
if ($NotesFile) {
  $notes = [IO.File]::ReadAllText((Resolve-Path $NotesFile).Path, [Text.Encoding]::UTF8)
  $problems = Test-ReleaseNotes $notes
  if ($problems.Count) { throw "Release notes in ${NotesFile}:`n  $($problems -join "`n  ")" }
  Write-Host '  notes file OK'
} elseif ($release) {
  $problems = Test-ReleaseNotes ([string]$release.body)
  if ($problems.Count) { Write-Warning "Current release notes: $($problems -join '; ') (fix with -NotesFile)" } else { Write-Host '  current notes OK' }
}

# ---------------------------------------------------------------- publish
if ($DryRun -or -not $release) {
  Write-Host "`nDry run: the release was not changed. Files are in $Work"
  if ($newSigs.Count) { Write-Host "  would upload: $((($newSigs + $latest) | ForEach-Object { Split-Path -Leaf $_ }) -join ', ')" }
  return
}
Write-Step "Publish to $Tag"
if ($newSigs.Count) { Invoke-Native gh (@('release', 'upload', $Tag, '--repo', $GitHubRepo) + $newSigs) }
Invoke-Native gh @('release', 'upload', $Tag, '--repo', $GitHubRepo, '--clobber', $latest)
if ($NotesFile) { Invoke-Native gh @('release', 'edit', $Tag, '--repo', $GitHubRepo, '--notes-file', (Resolve-Path $NotesFile).Path) }
# CI leaves the release as a draft until everything is signed: publish it now.
if ($release.isDraft) { Invoke-Native gh @('release', 'edit', $Tag, '--repo', $GitHubRepo, '--draft=false', '--latest') }
Write-Host "Done: $($release.url)"
