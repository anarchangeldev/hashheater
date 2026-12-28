<#
.SYNOPSIS
  Build the Windows release of HashHeater for a tag, reproducibly, and sign
  the updater bundle. See docs/RELEASING.md.

.DESCRIPTION
  - Builds the exact tag in a separate, clean git worktree (default:
    <repo>-build next to this checkout; its target\ is kept between runs).
  - Fails unless Cargo.toml and crates/gui/tauri.conf.json carry the tag's
    version; every cargo call uses --locked.
  - Remaps local paths (user profile, cargo home, the build directory) so
    they don't end up in the published binaries, then scans the binaries
    and fails if any local path is left.
  - Builds the NSIS installer and the MSI without Tauri's own updater
    signing (which prompts for a password on Windows) and signs the
    installer afterwards with scripts/release-tools.mjs: the key is read
    from the key file into the signing process's environment only.
  - Writes everything into dist\<tag>\ and prints SHA-256 of every file.
  - Uploads to the GitHub release only with -Upload.

.EXAMPLE
  .\scripts\build-windows.ps1 -Tag v0.2.2            # build, sign, check; no upload
  .\scripts\build-windows.ps1 -Tag v0.2.2 -Upload    # ... and upload to the release
#>
[CmdletBinding()]
param(
  [Parameter(Mandatory = $true)][ValidatePattern('^v\d+\.\d+\.\d+([-+][0-9A-Za-z.-]+)?$')][string]$Tag,
  [string]$BuildDir,
  [string]$KeyFile = (Join-Path $env:USERPROFILE '.tauri\hashheater-updater.key'),
  [switch]$Upload,
  [switch]$NoFetch,
  [switch]$NoSign
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-Native {
  # Run a native command and stop on a non-zero exit code.
  param([string]$Exe, [string[]]$Arguments, [string]$Cwd)
  if ($Cwd) { Push-Location $Cwd }
  try {
    & $Exe @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Exe $($Arguments -join ' ') failed with exit code $LASTEXITCODE" }
  } finally {
    if ($Cwd) { Pop-Location }
  }
}

function Write-Step([string]$Text) { Write-Host "`n==> $Text" -ForegroundColor Cyan }

$Repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Tools = Join-Path $Repo 'scripts\release-tools.mjs'
$Version = $Tag.Substring(1)
$Target = 'x86_64-pc-windows-msvc'
if (-not $BuildDir) { $BuildDir = "$Repo-build" }
$Dist = Join-Path $Repo "dist\$Tag"

# ---------------------------------------------------------------- source
Write-Step "Source: $Tag in a clean worktree"
if (-not $NoFetch) { Invoke-Native git @('-C', $Repo, 'fetch', '--quiet', 'origin', "refs/tags/${Tag}:refs/tags/$Tag") }
$commit = (& git -C $Repo rev-parse --verify --quiet "refs/tags/$Tag^{commit}")
if (-not $commit) { throw "Tag $Tag not found" }

if (-not (Test-Path (Join-Path $BuildDir '.git'))) {
  Invoke-Native git @('-C', $Repo, 'worktree', 'add', '--detach', $BuildDir, $commit)
} else {
  Invoke-Native git @('-C', $BuildDir, 'checkout', '--quiet', '--force', '--detach', $commit)
}
# Everything not in the tag goes, except the build cache.
Invoke-Native git @('-C', $BuildDir, 'clean', '-ffdxq', '-e', '/target/')
$status = (& git -C $BuildDir status --porcelain)
if ($status) { throw "Build worktree is not clean:`n$status" }
$head = (& git -C $BuildDir rev-parse HEAD)
if ($head -ne $commit) { throw "Build worktree is at $head, expected $commit" }
$BuildDir = (Resolve-Path $BuildDir).Path
Write-Host "  $BuildDir at $commit"

# The version is not patched here (that would break --locked): it must be in the tag.
$cargoVersion = (Select-String -Path (Join-Path $BuildDir 'Cargo.toml') -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$tauriVersion = (Get-Content -Raw (Join-Path $BuildDir 'crates\gui\tauri.conf.json') | ConvertFrom-Json).version
if ($cargoVersion -ne $Version -or $tauriVersion -ne $Version) {
  throw "Tag $Tag but Cargo.toml says $cargoVersion and tauri.conf.json says $tauriVersion"
}

if (-not $NoSign -and -not (Test-Path $KeyFile)) { throw "Signing key not found: $KeyFile (or pass -NoSign)" }

# ---------------------------------------------------------------- environment
# Only for this script's child processes; restored at the end.
$saved = @{}
foreach ($name in 'CARGO_ENCODED_RUSTFLAGS', 'RUSTFLAGS', 'CI', 'TAURI_SIGNING_PRIVATE_KEY', 'TAURI_SIGNING_PRIVATE_KEY_PASSWORD') {
  $saved[$name] = [Environment]::GetEnvironmentVariable($name, 'Process')
}

try {
  $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
  $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
  # rustc: when several prefixes match, the last one wins, so the most specific comes last.
  $flags = @(
    "--remap-path-prefix=$($env:USERPROFILE)=~",
    "--remap-path-prefix=$rustupHome=/rustup",
    "--remap-path-prefix=$cargoHome=/cargo",
    "--remap-path-prefix=$BuildDir=."
  )
  # Encoded form: separated by 0x1F, so paths with spaces survive.
  $env:CARGO_ENCODED_RUSTFLAGS = $flags -join [char]0x1f
  Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
  # No updater signing inside tauri build (it would prompt for a password).
  Remove-Item Env:TAURI_SIGNING_PRIVATE_KEY -ErrorAction SilentlyContinue
  $env:CI = 'true'

  # ------------------------------------------------------------ build
  Write-Step 'UI dependencies (npm ci)'
  Invoke-Native npm.cmd @('ci', '--no-audit', '--no-fund') (Join-Path $BuildDir 'ui')
  $tauriCli = Join-Path $BuildDir 'ui\node_modules\@tauri-apps\cli\tauri.js'

  Write-Step 'Desktop app: NSIS installer + MSI'
  # A config file, not inline JSON: Windows PowerShell mangles quotes in native arguments.
  $override = Join-Path $BuildDir 'target\release-override.json'
  New-Item -ItemType Directory -Force (Split-Path $override) | Out-Null
  Set-Content -Path $override -Value '{"bundle":{"createUpdaterArtifacts":false}}' -Encoding ascii
  Invoke-Native node @($tauriCli, 'build', '--target', $Target, '--bundles', 'nsis,msi', '--config', $override, '--', '--locked') (Join-Path $BuildDir 'crates\gui')

  Write-Step 'Command-line tool (with the dashboard embedded)'
  Invoke-Native cargo @('build', '--release', '--locked', '-p', 'hashheater', '--features', 'embed-ui', '--target', $Target) $BuildDir

  # ------------------------------------------------------------ collect
  Write-Step "Collect into $Dist"
  if (Test-Path $Dist) { Remove-Item -Recurse -Force $Dist }
  New-Item -ItemType Directory -Force $Dist | Out-Null
  $rel = Join-Path $BuildDir "target\$Target\release"
  $setup = Get-ChildItem (Join-Path $rel 'bundle\nsis') -Filter "*_${Version}_*-setup.exe" | Select-Object -First 1
  $msi = Get-ChildItem (Join-Path $rel 'bundle\msi') -Filter "*_${Version}_*.msi" | Select-Object -First 1
  if (-not $setup) { throw "No NSIS installer for $Version" }
  if (-not $msi) { throw "No MSI for $Version" }
  Copy-Item $setup.FullName, $msi.FullName $Dist
  $cli = Join-Path $Dist "hashheater-$Target.exe"
  Copy-Item (Join-Path $rel 'hashheater.exe') $cli
  $setupOut = Join-Path $Dist $setup.Name

  # ------------------------------------------------------------ sign
  if (-not $NoSign) {
    Write-Step 'Sign the updater bundle'
    Invoke-Native node @($Tools, 'sign', $KeyFile, $Version, $setupOut) $BuildDir
    Invoke-Native node @($Tools, 'verify', '--conf', (Join-Path $BuildDir 'crates\gui\tauri.conf.json'), $setupOut)
  }

  # ------------------------------------------------------------ check
  Write-Step 'No local paths in the binaries'
  # The installers are compressed, so also scan the programs they contain.
  $programs = Get-ChildItem $rel -Filter '*.exe' -File | ForEach-Object FullName
  Invoke-Native node (@($Tools, 'scan', '--forbid', $BuildDir, '--forbid', $Repo) + $programs + @($Dist)) $BuildDir

  Write-Step 'SHA-256'
  $sums = Join-Path $Repo "dist\SHA256SUMS-$Tag-windows.txt"
  $files = Get-ChildItem $Dist -File | ForEach-Object FullName
  $lines = & node $Tools sha256 @files
  if ($LASTEXITCODE -ne 0) { throw 'sha256 failed' }
  $lines | Set-Content -Path $sums -Encoding ascii
  $lines | ForEach-Object { Write-Host "  $_" }

  # ------------------------------------------------------------ upload
  if ($Upload) {
    Write-Step "Upload to the $Tag release"
    Invoke-Native gh (@('release', 'upload', $Tag, '--clobber', '--repo', 'anarchangeldev/hashheater') + $files)
    Write-Host 'Uploaded. Now refresh latest.json: .\scripts\sign-and-publish.ps1 -Tag' $Tag
  } else {
    Write-Host "`nDry run: nothing uploaded. Files are in $Dist"
  }
} finally {
  foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name], 'Process') }
}
