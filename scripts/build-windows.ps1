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

  wintun.dll (optional): set NEXUS_WINTUN_DLL to the official amd64
  wintun.dll (wintun\bin\amd64\wintun.dll from the zip on wintun.net) to
  embed it in ArcadiaNexus.exe for the friend installer. Before building,
  this script checks its Authenticode signature (Valid, signed by
  "WireGuard LLC") and that it is an amd64 PE file, and stops otherwise.
  Its SHA-256 goes into the summary and BUILD-INFO.txt. Without the
  variable the exe has no embedded DLL and uses a wintun.dll next to it.
  The DLL is never committed and nothing is downloaded.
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

# Optional embedded wintun.dll (see the help above): check it before cargo
# sees it; build.rs embeds it only when the variable is set.
$wintunInfo = 'not embedded (NEXUS_WINTUN_DLL not set)'
if ($env:NEXUS_WINTUN_DLL) {
  $dll = $env:NEXUS_WINTUN_DLL
  function Stop-Wintun([string]$Why) {
    Write-Host "NEXUS_WINTUN_DLL ($dll): $Why" -ForegroundColor Red
    Write-Host 'Use the official amd64 wintun.dll from https://www.wintun.net/ (wintun\bin\amd64\wintun.dll), or clear the variable to build without it.' -ForegroundColor Red
    exit 1
  }
  if (-not (Test-Path -LiteralPath $dll -PathType Leaf)) { Stop-Wintun 'the file does not exist.' }
  $dll = (Resolve-Path -LiteralPath $dll).Path
  $sig = Get-AuthenticodeSignature -LiteralPath $dll
  if ($sig.Status -ne 'Valid') { Stop-Wintun "the signature is not valid ($($sig.Status))." }
  if (-not $sig.SignerCertificate -or $sig.SignerCertificate.Subject -notmatch 'WireGuard LLC') {
    Stop-Wintun "it is not signed by WireGuard LLC (signer: $($sig.SignerCertificate.Subject))."
  }
  $bytes = [System.IO.File]::ReadAllBytes($dll)
  $isAmd64 = $false
  if ($bytes.Length -gt 0x40 -and $bytes[0] -eq 0x4D -and $bytes[1] -eq 0x5A) {
    $pe = [System.BitConverter]::ToInt32($bytes, 0x3C)
    if ($pe -gt 0 -and $pe + 6 -le $bytes.Length -and
        $bytes[$pe] -eq 0x50 -and $bytes[$pe + 1] -eq 0x45 -and $bytes[$pe + 2] -eq 0 -and $bytes[$pe + 3] -eq 0) {
      $isAmd64 = ([System.BitConverter]::ToUInt16($bytes, $pe + 4) -eq 0x8664)
    }
  }
  if (-not $isAmd64) { Stop-Wintun 'it is not an amd64 (x64) DLL.' }
  $hash = (Get-FileHash -LiteralPath $dll -Algorithm SHA256).Hash.ToLower()
  $env:NEXUS_WINTUN_DLL = $dll
  $wintunInfo = "embedded $dll (SHA-256 $hash)"
  Write-Host "wintun.dll: $wintunInfo" -ForegroundColor Cyan
}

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
  "Checkout: $Root",
  "Wintun:  $wintunInfo"
) + ($steps | ForEach-Object { "  $_" })
if ($NoDeploy) { $lines += 'Deploy:  skipped (-NoDeploy)' }
elseif ($failed) { $lines += 'Deploy:  nothing deployed' }
else { $lines += "Deploy:  $($deployed -join ', ') -> $Out" }

Write-Host ''
$lines | ForEach-Object { Write-Host $_ }
if (-not $NoDeploy) { $lines | Set-Content -Path (Join-Path $Out 'BUILD-INFO.txt') -Encoding UTF8 }
if ($failed) { exit 1 } else { exit 0 }
