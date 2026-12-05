# End-to-end test of watchdog_service.exe on a real Windows machine (CI).
# Installs the service, supervises ping.exe, kills it, checks it is restarted,
# restarts the service (adoption, no duplicates), disables it, uninstalls.
# Must run elevated.
param(
    [Parameter(Mandatory = $true)][string]$ServiceExe
)
$ErrorActionPreference = 'Stop'

$exe = (Resolve-Path $ServiceExe).Path
$data = Join-Path $env:ProgramData 'WatchDogPro'
$configPath = Join-Path $data 'config.json'
$ping = Join-Path $env:SystemRoot 'System32\PING.EXE'

function Write-Config([bool]$enabled) {
    New-Item -ItemType Directory -Force $data | Out-Null
    $config = @{
        version             = 1
        check_interval_secs = 1
        processes           = @(@{
                id                 = 'ping'
                name               = 'Ping'
                path               = $ping
                args               = '-n 3600 127.0.0.1'
                run_as             = 'system'
                enabled            = $enabled
                restart_delay_secs = 1
            })
    }
    $config | ConvertTo-Json -Depth 5 | Set-Content -Path $configPath -Encoding utf8
}

function Get-WdStatus {
    $out = & $exe status 2>$null
    if ($LASTEXITCODE -ne 0) { return $null }
    return ($out | Out-String | ConvertFrom-Json)
}

function Wait-For([string]$what, [scriptblock]$condition, [int]$timeout = 40) {
    $deadline = (Get-Date).AddSeconds($timeout)
    while ((Get-Date) -lt $deadline) {
        $s = Get-WdStatus
        if ($s -and (& $condition $s)) { return $s }
        Start-Sleep -Milliseconds 500
    }
    throw "Timed out waiting for: $what. Last status: $(Get-WdStatus | ConvertTo-Json -Depth 5)"
}

function Get-PingCount { @(Get-Process -Name PING -ErrorAction SilentlyContinue).Count }

try {
    Write-Config $true

    Write-Host '== install'
    & $exe install
    if ($LASTEXITCODE -ne 0) { throw 'install failed' }

    Write-Host '== process is started'
    $s = Wait-For 'ping running' { param($s) $s.processes[0].state -eq 'running' }
    $first = $s.processes[0].pid
    Write-Host "ping running, pid $first"

    Write-Host '== process is restarted after being killed'
    # taskkill enables SeDebugPrivilege, needed to kill a process owned by SYSTEM.
    taskkill.exe /F /PID $first | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "taskkill failed for pid $first" }
    $s = Wait-For 'ping restarted' { param($s) $s.processes[0].state -eq 'running' -and $s.processes[0].pid -ne $first }
    Write-Host "restarted: pid $($s.processes[0].pid), restarts $($s.processes[0].restarts)"
    if ($s.processes[0].restarts -lt 1) { throw 'restart was not counted' }

    Write-Host '== service restart adopts the running process (no duplicate)'
    $before = $s.processes[0].pid
    & $exe stop;  if ($LASTEXITCODE -ne 0) { throw 'stop failed' }
    if ((Get-PingCount) -ne 1) { throw 'process should keep running while the service is stopped' }
    & $exe start; if ($LASTEXITCODE -ne 0) { throw 'start failed' }
    $s = Wait-For 'ping adopted' { param($s) $s.processes[0].state -eq 'running' }
    if ($s.processes[0].pid -ne $before) { throw "expected adopted pid $before, got $($s.processes[0].pid)" }
    Start-Sleep -Seconds 3
    if ((Get-PingCount) -ne 1) { throw "expected exactly one ping.exe, found $(Get-PingCount)" }

    Write-Host '== disabling the process terminates it'
    Write-Config $false
    Wait-For 'ping disabled' { param($s) $s.processes[0].state -eq 'disabled' } | Out-Null
    Start-Sleep -Seconds 2
    if ((Get-PingCount) -ne 0) { throw 'disabled process is still running' }

    Write-Host '== data directory is locked down'
    $acl = Get-Acl $data
    $acl.Access | Format-Table IdentityReference, FileSystemRights, IsInherited -AutoSize | Out-String | Write-Host
    $userWrite = $acl.Access | Where-Object {
        $_.IdentityReference -match 'Users$' -and
        ($_.FileSystemRights -band [System.Security.AccessControl.FileSystemRights]::WriteData)
    }
    if ($userWrite) { throw 'BUILTIN\Users can write to the data directory' }

    Write-Host '== uninstall'
    & $exe uninstall
    if ($LASTEXITCODE -ne 0) { throw 'uninstall failed' }
    if (Get-Service WatchDogPro -ErrorAction SilentlyContinue) { throw 'service still registered' }

    Write-Host 'SMOKE TEST PASSED'
}
finally {
    $log = Get-ChildItem (Join-Path $data 'logs') -Filter *.log -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime | Select-Object -Last 1
    if ($log) {
        Write-Host "== service log ($($log.Name))"
        Get-Content $log.FullName | Write-Host
    }
    & $exe uninstall 2>$null | Out-Null
    if ((Get-PingCount) -gt 0) { taskkill.exe /F /IM PING.EXE 2>$null | Out-Null }
}
# Only reached when no step threw; don't let a cleanup command's exit code leak.
exit 0
