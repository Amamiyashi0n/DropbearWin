[CmdletBinding()]
param(
    [ValidateSet('all', 'x64', 'x86')]
    [string]$Architecture = 'x64',
    [switch]$Clean,
    [switch]$Test,
    [switch]$TestOnly,
    [switch]$NoWslBridge,
    [int]$Jobs = 0,
    [string]$Distro = 'Debian',
    [switch]$Deploy
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repoWin = Split-Path -Parent $PSScriptRoot
$repoLinux = '/mnt/' + $repoWin.Substring(0, 1).ToLower() + $repoWin.Substring(2).Replace('\', '/')

$flags = @("--architecture $Architecture")
if ($Jobs -gt 0) { $flags += "--jobs $Jobs" }
if ($Clean) { $flags += '--clean' }
if ($TestOnly) { $flags += '--test-only' } elseif ($Test) { $flags += '--test' }
if ($NoWslBridge) { $flags += '--no-wsl-bridge' }
$flagStr = $flags -join ' '
$bashCmd = "set -euo pipefail; cd '$repoLinux'; bash scripts/build-cross.sh $flagStr"

Write-Output "=== DropbearWin Unified Build (Single WSL Cache) ==="
Write-Output "  Repo  : $repoWin ($repoLinux)"
Write-Output "  Flags : $flagStr"

$dbwBridge = 'C:\Program Files\DropbearWin\wsl-bridge.exe'
$stdBridge = 'C:\Program Files\wsl-bridge\wsl-bridge.exe'
if (Test-Path -LiteralPath $dbwBridge) {
    & $dbwBridge exec -- bash -lc $bashCmd
} elseif (Test-Path -LiteralPath $stdBridge) {
    & $stdBridge bash -lc $bashCmd
} else {
    & C:\Windows\System32\wsl.exe -d $Distro --exec /usr/bin/bash -lc $bashCmd
}
if ($LASTEXITCODE -ne 0) {
    throw "WSL build/test failed with exit code $LASTEXITCODE"
}
if ($TestOnly) { return }

$manifestPath = Join-Path $repoWin 'dist\build-manifest.json'
if (Test-Path -LiteralPath $manifestPath) {
    Write-Output "=== Release Manifest ($manifestPath) ==="
    Get-Content -LiteralPath $manifestPath
}

if ($Deploy) {
    $srcExe = Join-Path $repoWin 'dist\dropbear-win-x64.exe'
    $dstDir = 'C:\Program Files\DropbearWin'
    $dstExe = Join-Path $dstDir 'dropbear-win-x64.exe'
    if (-not (Test-Path -LiteralPath $srcExe)) {
        throw "Built x64 release EXE not found: $srcExe"
    }
    if (Test-Path -LiteralPath $dstExe) {
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        $null = & $dstExe --hot-status 2>$null
        $hasSupervisor = ($LASTEXITCODE -eq 0)
        $ErrorActionPreference = $prevEap
        if ($hasSupervisor) {
            Write-Output '=== Zero-Downtime Rolling Hot-Upgrade via --hot-upgrade ==='
            & $dstExe --hot-upgrade $srcExe
            if ($LASTEXITCODE -ne 0) {
                throw "hot-upgrade failed with exit code $LASTEXITCODE"
            }
            Write-Output 'DEPLOY_HOT_OK'
            return
        }
    }
    & $srcExe --install-autostart
    if ($LASTEXITCODE -ne 0) {
        throw "--install-autostart failed with exit code $LASTEXITCODE"
    }
    Write-Output 'DEPLOY_OK'
}
