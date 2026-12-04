<#
.SYNOPSIS
  Checks that this Windows PC has everything to build, test and run
  Arcadia Nexus locally, and optionally installs what is missing.

.EXAMPLE
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Check-Setup.ps1
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Check-Setup.ps1 -Install
  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\Check-Setup.ps1 -Install -Clone

  -Install  installs missing tools with winget and rustup (may ask for admin
            for Visual Studio Build Tools).
  -Clone    clones the repo into <Base>\repo if it is not there yet.
  -Branch   the branch -Clone checks out (default main).
  -Base     the project folder. Default: the folder above the repo when
            this script runs from <Base>\repo\scripts, else
            D:\Development\Arcadia Nexus.

  Exit code 0 when every required item is OK, 1 otherwise.
  Writes nothing outside -Base except what the installers install.
#>
param(
  [switch]$Install,
  [switch]$Clone,
  [string]$Base = '',
  [string]$Branch = 'main',
  [string]$RepoUrl = 'https://github.com/JulienMSorel/arcadia-nexus.git'
)

$ErrorActionPreference = 'Continue'
if (-not $Base) {
  $repoGuess = Split-Path -Parent $PSScriptRoot
  if ((Split-Path -Leaf $repoGuess) -eq 'repo' -and (Test-Path (Join-Path $repoGuess '.git'))) {
    $Base = Split-Path -Parent $repoGuess
  } else {
    $Base = 'D:\Development\Arcadia Nexus'
  }
}
$results = New-Object System.Collections.ArrayList

function Add-Result([string]$Name, [string]$State, [string]$Detail, [bool]$Required = $true) {
  [void]$results.Add([pscustomobject]@{ Item = $Name; State = $State; Required = $Required; Detail = $Detail })
}

function Has-Command([string]$Cmd) {
  return [bool](Get-Command $Cmd -ErrorAction SilentlyContinue)
}

function Refresh-Path {
  $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
  $user = [Environment]::GetEnvironmentVariable('Path', 'User')
  $cargoBin = Join-Path $env:USERPROFILE '.cargo\bin'
  $env:Path = "$machine;$user;$cargoBin"
}

function Winget-Install([string]$Id, [string]$Extra = '') {
  if (-not (Has-Command 'winget')) {
    Write-Host "  winget not found: install '$Id' by hand." -ForegroundColor Yellow
    return
  }
  Write-Host "  Installing $Id ..." -ForegroundColor Cyan
  if ($Extra) {
    winget install --id $Id -e --accept-source-agreements --accept-package-agreements --override $Extra
  } else {
    winget install --id $Id -e --accept-source-agreements --accept-package-agreements
  }
  Refresh-Path
}

Refresh-Path
Write-Host "Arcadia Nexus: checking this PC" -ForegroundColor Cyan

# 1. Windows 64-bit
$os = Get-CimInstance Win32_OperatingSystem
if ([Environment]::Is64BitOperatingSystem) {
  Add-Result 'Windows 64-bit' 'OK' "$($os.Caption) $($os.Version)"
} else {
  Add-Result 'Windows 64-bit' 'MISSING' '64-bit Windows 10 or 11 is required'
}

# 2. Git
if (-not (Has-Command 'git') -and $Install) { Winget-Install 'Git.Git' }
if (Has-Command 'git') { Add-Result 'Git' 'OK' ((git --version) -join ' ') }
else { Add-Result 'Git' 'MISSING' 'winget install --id Git.Git -e' }

# 3. GitHub CLI (the coordinator opens PRs with it)
if (-not (Has-Command 'gh') -and $Install) { Winget-Install 'GitHub.cli' }
if (Has-Command 'gh') {
  gh auth status *> $null
  if ($LASTEXITCODE -eq 0) { Add-Result 'GitHub CLI' 'OK' 'logged in' }
  else { Add-Result 'GitHub CLI' 'ACTION' 'run: gh auth login (GitHub.com, HTTPS, browser)' }
} else { Add-Result 'GitHub CLI' 'MISSING' 'winget install --id GitHub.cli -e' }

# 4. Visual Studio Build Tools: MSVC linker + Windows SDK (Rust on Windows needs them)
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
function Find-Msvc {
  if (-not (Test-Path $vswhere)) { return $null }
  $p = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
  if ($p) { return $p } else { return $null }
}
$msvc = Find-Msvc
if (-not $msvc -and $Install) {
  Winget-Install 'Microsoft.VisualStudio.2022.BuildTools' '--quiet --wait --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
  $msvc = Find-Msvc
}
if ($msvc) { Add-Result 'MSVC C++ build tools' 'OK' $msvc }
else { Add-Result 'MSVC C++ build tools' 'MISSING' 'Visual Studio 2022 Build Tools with "Desktop development with C++"' }

$sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
if (Test-Path $sdk) {
  $v = (Get-ChildItem $sdk -Directory | Sort-Object Name | Select-Object -Last 1).Name
  Add-Result 'Windows 10/11 SDK' 'OK' $v
} else { Add-Result 'Windows 10/11 SDK' 'MISSING' 'comes with the C++ build tools workload' }

# 5. Rust (rustup, MSVC toolchain, rustfmt, clippy)
if (-not (Has-Command 'rustup') -and $Install) { Winget-Install 'Rustlang.Rustup' }
if (Has-Command 'rustup') {
  if ($Install) {
    rustup toolchain install stable-x86_64-pc-windows-msvc --profile minimal *> $null
    rustup default stable-x86_64-pc-windows-msvc *> $null
    rustup component add rustfmt clippy *> $null
  }
  $host_ = (rustup show active-toolchain 2>$null) -join ' '
  if ($host_ -match 'msvc') { Add-Result 'Rust toolchain' 'OK' $host_ }
  else { Add-Result 'Rust toolchain' 'ACTION' "active: '$host_'. Run: rustup default stable-x86_64-pc-windows-msvc" }
  $comps = (rustup component list --installed 2>$null) -join ' '
  foreach ($c in @('rustfmt', 'clippy')) {
    if ($comps -match $c) { Add-Result $c 'OK' 'installed' }
    else { Add-Result $c 'MISSING' "rustup component add $c" }
  }
} else {
  Add-Result 'Rust toolchain' 'MISSING' 'winget install --id Rustlang.Rustup -e'
}

# 6. A real compile and link (proves rustc + MSVC linker work together, offline)
if ((Has-Command 'cargo') -and $msvc) {
  $tmp = Join-Path $env:TEMP ('nexus-check-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
  New-Item -ItemType Directory -Path (Join-Path $tmp 'src') -Force | Out-Null
  Set-Content -Path (Join-Path $tmp 'Cargo.toml') -Encoding ASCII -Value "[package]`nname = `"nexus_check`"`nversion = `"0.1.0`"`nedition = `"2021`"`n"
  Set-Content -Path (Join-Path $tmp 'src\main.rs') -Encoding ASCII -Value 'fn main() { println!("ok"); }'
  $out = & cargo run --quiet --offline --manifest-path (Join-Path $tmp 'Cargo.toml') 2>&1
  if ($LASTEXITCODE -eq 0 -and ($out -join '') -match 'ok') { Add-Result 'Compile + link test' 'OK' 'a test program built and ran' }
  else { Add-Result 'Compile + link test' 'MISSING' (($out | Select-Object -Last 3) -join ' | ') }
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
} else {
  Add-Result 'Compile + link test' 'SKIPPED' 'needs cargo and the MSVC build tools'
}

# 7. Claude Code on this PC (the coordinator runs here)
if (Has-Command 'claude') { Add-Result 'Claude Code CLI' 'OK' ((claude --version 2>$null) -join ' ') $false }
else { Add-Result 'Claude Code CLI' 'OPTIONAL' 'the Claude desktop app (Code tab) is enough; the CLI is optional' $false }

# 8. Project folder and clone
if (-not (Test-Path $Base)) { New-Item -ItemType Directory -Path $Base -Force | Out-Null }
$repo = Join-Path $Base 'repo'
if (-not (Test-Path (Join-Path $repo '.git')) -and $Clone -and (Has-Command 'git')) {
  git clone -b $Branch $RepoUrl $repo
}
if (Test-Path (Join-Path $repo '.git')) {
  $origin = (git -C $repo remote get-url origin 2>$null) -join ''
  if ($origin -match 'arcadia-nexus') { Add-Result 'Repo clone' 'OK' $repo }
  else { Add-Result 'Repo clone' 'ACTION' "$repo points to '$origin'" }
} else { Add-Result 'Repo clone' 'MISSING' "git clone -b $Branch $RepoUrl `"$repo`"  (or run with -Clone)" }

$launcher = Join-Path $Base 'Build-Nexus.cmd'
if (-not (Test-Path $launcher) -and (Test-Path (Join-Path $repo 'scripts\Build-Nexus.cmd'))) {
  Copy-Item (Join-Path $repo 'scripts\Build-Nexus.cmd') $launcher
}
if (Test-Path $launcher) { Add-Result 'Build-Nexus.cmd' 'OK' $launcher }
else { Add-Result 'Build-Nexus.cmd' 'MISSING' "copy repo\scripts\Build-Nexus.cmd to $Base" }

# 9. Disk space for builds (target folders, worktrees)
$drive = (Split-Path -Qualifier $Base).TrimEnd(':')
$free = (Get-PSDrive $drive -ErrorAction SilentlyContinue).Free
if ($free) {
  $gb = [math]::Round($free / 1GB, 1)
  if ($gb -ge 15) { Add-Result "Free space on ${drive}:" 'OK' "$gb GB" }
  else { Add-Result "Free space on ${drive}:" 'ACTION' "$gb GB; keep at least 15 GB for builds and 3 worktrees" }
}

# 10. Running (not building) the network needs admin for the virtual adapter
$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if ($admin) { Add-Result 'Administrator' 'OK' 'this shell is elevated' $false }
else { Add-Result 'Administrator' 'INFO' 'not needed to build; the network service will ask once when installed' $false }

Write-Host ''
foreach ($r in $results) {
  $color = 'Green'
  if ($r.State -eq 'MISSING') { $color = 'Red' }
  elseif ($r.State -eq 'ACTION') { $color = 'Yellow' }
  elseif ($r.State -ne 'OK') { $color = 'Gray' }
  Write-Host ('{0,-26} {1,-8} {2}' -f $r.Item, $r.State, $r.Detail) -ForegroundColor $color
}

$bad = @($results | Where-Object { $_.Required -and ($_.State -eq 'MISSING' -or $_.State -eq 'ACTION') })
Write-Host ''
if ($bad.Count -eq 0) {
  Write-Host 'Everything needed to build Arcadia Nexus on this PC is ready.' -ForegroundColor Green
  exit 0
} else {
  Write-Host "$($bad.Count) item(s) to fix. Run again with -Install, or follow the hints above." -ForegroundColor Yellow
  exit 1
}
