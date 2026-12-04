<#
.SYNOPSIS
  Builds and tests Arcadia Nexus on Windows and, unless -NoDeploy, deploys
  the binaries to the project folder.

.EXAMPLE
  # A worker checking its worktree (no deploy):
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\build-windows.ps1 -Root . -NoDeploy
  # Through the launcher (fetches a branch, builds, tests, deploys):
  Build-Nexus.cmd -Ref claude/P1-02-coordinator-api

  -Root       the checkout to build (default: the repo this script is in).
  -Ref        fetch this branch from origin and check it out first (detached).
  -Out        where to deploy (default: the folder above -Root).
  -NoDeploy   build and test only.
  -SkipTests  no clippy and no tests (faster, riskier).
  -DevBuild   debug build instead of release.

  Order: fmt --check, clippy -D warnings, test, build. Nothing is deployed
  if any step fails (exit code 1). Superseded binaries move to Out\Old\<time>.
  A summary is printed and written to Out\BUILD-INFO.txt.
#>
param(
  [string]$Root = '',
  [string]$Ref = '',
  [string]$Out = '',
  [switch]$NoDeploy,
  [switch]$SkipTests,
  [switch]$DevBuild
)

$ErrorActionPreference = 'Stop'
if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
$Root = (Resolve-Path $Root).Path
if (-not $Out) { $Out = Split-Path -Parent $Root }
$cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
if ($env:Path -notmatch [regex]::Escape($cargoBin)) { $env:Path = "$cargoBin;$env:Path" }

$started = Get-Date
$steps = New-Object System.Collections.ArrayList
$failed = $false

function Step([string]$Name, [scriptblock]$Body) {
  if ($script:failed) { [void]$script:steps.Add("$Name : skipped"); return }
  Write-Host "== $Name" -ForegroundColor Cyan
  $t = Get-Date
  & $Body
  $secs = [math]::Round(((Get-Date) - $t).TotalSeconds)
  if ($LASTEXITCODE -ne 0) {
    $script:failed = $true
    [void]$script:steps.Add("$Name : FAILED (${secs}s)")
    Write-Host "== $Name FAILED" -ForegroundColor Red
  } else {
    [void]$script:steps.Add("$Name : ok (${secs}s)")
  }
}

Push-Location $Root
try {
  if ($Ref) {
    $dirty = (git status --porcelain) -join ''
    if ($dirty) { throw "The checkout at $Root has uncommitted changes; commit or stash them first." }
    Step "fetch $Ref" { git fetch origin $Ref; if ($LASTEXITCODE -eq 0) { git -c advice.detachedHead=false checkout --detach FETCH_HEAD } }
    git fetch origin main --quiet 2>$null
    git merge-base --is-ancestor origin/main HEAD 2>$null
    if ($LASTEXITCODE -ne 0) {
      Write-Host "WARNING: $Ref does not contain the latest origin/main." -ForegroundColor Yellow
      $global:LASTEXITCODE = 0
    }
  }
  $commit = (git rev-parse --short HEAD) -join ''
  $branch = (git rev-parse --abbrev-ref HEAD) -join ''
  if ($Ref) { $branch = $Ref }

  Step 'cargo fmt --check' { cargo fmt --all -- --check }
  if (-not $SkipTests) {
    Step 'cargo clippy' { cargo clippy --workspace --all-targets --locked -- -D warnings }
    Step 'cargo test' { cargo test --workspace --locked }
  }
  $profileArgs = @('--release')
  $profileDir = 'release'
  if ($DevBuild) { $profileArgs = @(); $profileDir = 'debug' }
  Step 'cargo build' { cargo build --workspace --locked @profileArgs }

  $deployed = @()
  if (-not $failed -and -not $NoDeploy) {
    $map = [ordered]@{ 'nexus-app.exe' = 'ArcadiaNexus.exe'; 'nexus-coord.exe' = 'ArcadiaNexusCoord.exe' }
    $targetDir = $env:CARGO_TARGET_DIR
    if (-not $targetDir) { $targetDir = Join-Path $Root 'target' }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $old = Join-Path $Out ("Old\" + $stamp)
    foreach ($k in $map.Keys) {
      $src = Join-Path $targetDir (Join-Path $profileDir $k)
      $dst = Join-Path $Out $map[$k]
      if (-not (Test-Path $src)) { continue }
      if (Test-Path $dst) {
        New-Item -ItemType Directory -Path $old -Force | Out-Null
        Move-Item $dst (Join-Path $old $map[$k]) -Force
      }
      Copy-Item $src $dst -Force
      $deployed += $map[$k]
    }
  }
} finally {
  Pop-Location
}

$state = 'OK'
if ($failed) { $state = 'FAILED' }
$total = [math]::Round(((Get-Date) - $started).TotalSeconds)
$lines = @(
  "Arcadia Nexus build: $state",
  "Date:    $($started.ToString('yyyy-MM-dd HH:mm:ss'))  (${total}s)",
  "Branch:  $branch",
  "Commit:  $commit",
  "Checkout: $Root"
) + ($steps | ForEach-Object { "  $_" })
if ($NoDeploy) { $lines += 'Deploy:  skipped (-NoDeploy)' }
elseif ($failed) { $lines += 'Deploy:  nothing deployed' }
else { $lines += "Deploy:  $($deployed -join ', ') -> $Out" }

Write-Host ''
$lines | ForEach-Object { Write-Host $_ }
if (-not $NoDeploy) { $lines | Set-Content -Path (Join-Path $Out 'BUILD-INFO.txt') -Encoding UTF8 }
if ($failed) { exit 1 } else { exit 0 }
