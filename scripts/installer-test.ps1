# Installs the NSIS bundle silently, checks the service is registered and
# answering, then uninstalls and checks it is gone. Must run elevated.
param(
    [Parameter(Mandatory = $true)][string]$Installer
)
$ErrorActionPreference = 'Stop'

function Wait-Until([string]$what, [scriptblock]$condition, [int]$timeout = 90) {
    $deadline = (Get-Date).AddSeconds($timeout)
    while ((Get-Date) -lt $deadline) {
        if (& $condition) { return }
        Start-Sleep -Seconds 1
    }
    throw "Timed out waiting for: $what"
}

$setup = (Resolve-Path $Installer).Path
Write-Host "== installing $setup"
$p = Start-Process -FilePath $setup -ArgumentList '/S' -Wait -PassThru
if ($p.ExitCode -ne 0) { throw "installer exit code $($p.ExitCode)" }

Wait-Until 'service running' {
    $svc = Get-Service WatchDogPro -ErrorAction SilentlyContinue
    $svc -and $svc.Status -eq 'Running'
}
$svc = Get-CimInstance Win32_Service -Filter "Name='WatchDogPro'"
Write-Host "service: $($svc.State), start mode $($svc.StartMode), path $($svc.PathName)"
if ($svc.StartMode -ne 'Auto') { throw 'service should start automatically' }

$serviceExe = $svc.PathName.Trim('"')
$installDir = Split-Path $serviceExe
$panel = Join-Path $installDir 'WatchDogPro.exe'
if (-not (Test-Path $panel)) { throw "panel not found at $panel" }
Write-Host "installed in $installDir"

& $serviceExe status
if ($LASTEXITCODE -ne 0) { throw 'service does not answer on the control pipe' }

Write-Host '== uninstalling'
$uninstaller = Join-Path $installDir 'uninstall.exe'
Start-Process -FilePath $uninstaller -ArgumentList '/S' -Wait
Wait-Until 'service removed' { -not (Get-Service WatchDogPro -ErrorAction SilentlyContinue) }
Wait-Until 'files removed' { -not (Test-Path $serviceExe) }
Write-Host 'INSTALLER TEST PASSED'
exit 0
