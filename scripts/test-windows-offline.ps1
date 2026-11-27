param([Parameter(Mandatory=$true)][string]$Directory)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Directory = (Resolve-Path -LiteralPath $Directory).Path
$install = Join-Path $env:RUNNER_TEMP 'CaptionFlow Offline acceptance'
$profiles = Get-NetFirewallProfile -PolicyStore PersistentStore
$powershell = "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
$data = Join-Path $env:LOCALAPPDATA 'CaptionFlow Offline'
function Installed-Process([string]$Program, [string[]]$Arguments, [int]$Timeout) {
    $child = Start-Process -FilePath $Program -ArgumentList $Arguments -PassThru
    if (-not $child.WaitForExit($Timeout)) { $child.Kill(); throw "Timed out: $Program" }
    if ($child.ExitCode -ne 0) { throw "$Program exited with code $($child.ExitCode)" }
}

try {
    Set-NetFirewallProfile -All -Enabled True
    $verify = Join-Path $install 'offline-firewall.ps1'
    try {
        Installed-Process (Join-Path $Directory 'CaptionFlow-Setup-Offline.exe') @('/S', "/D=$install") 600000
    } catch {
        if (Test-Path -LiteralPath (Join-Path $install 'portable/data')) {
            Get-ChildItem -LiteralPath (Join-Path $install 'portable/data') -Name | Write-Host
        }
        if (Test-Path -LiteralPath $verify) {
            & $powershell -NoProfile -ExecutionPolicy Bypass -File $verify -Action Install
        }
        throw
    }
    & $powershell -NoProfile -ExecutionPolicy Bypass -File $verify -Action Verify
    if ($LASTEXITCODE -ne 0) { throw 'Installed firewall rules are ineffective' }

    $python = Join-Path $install 'python/python.exe'
    # Compare the same public TCP endpoint from the unprotected test runner and installed Python.
    $address = (Resolve-DnsName github.com -Type A | Where-Object IPAddress | Select-Object -First 1).IPAddress
    $probe = @'
import socket
import sys

try:
    with socket.create_connection((sys.argv[1], 443), timeout=5):
        reachable = True
except OSError:
    reachable = False
assert reachable == (sys.argv[2] == "control"), (sys.argv[2], reachable)
'@
    & (Get-Command python).Source -B -c $probe $address control
    if ($LASTEXITCODE -ne 0) { throw 'Network control probe failed' }
    & $python -B -c $probe $address offline
    if ($LASTEXITCODE -ne 0) { throw 'Installed Python reached a remote TCP endpoint' }

    # A bad external proxy must not receive, or even interfere with, the local translator traffic.
    $env:HTTP_PROXY = 'http://192.0.2.1:12345'
    $env:NO_PROXY = ''
    $env:CAPTIONFLOW_SMOKE_EVIDENCE = Join-Path $Directory 'offline-gpui.json'
    Installed-Process (Join-Path $install 'CaptionFlowGPUI.exe') @('--smoke-test') 90000
    $smoke = Get-Content -LiteralPath $env:CAPTIONFLOW_SMOKE_EVIDENCE | ConvertFrom-Json
    if (-not $smoke.preview -or -not $smoke.shutdown_received) { throw 'Offline GPUI preview failed' }
    & $python -B (Join-Path $PSScriptRoot 'check-windows-offline.py') $install (Join-Path $Directory 'offline-inference.json')
    if ($LASTEXITCODE -ne 0) { throw 'Offline transcription/translation failed' }

    New-Item -ItemType File -Path (Join-Path $data 'preserve.txt') -Force | Out-Null
    Installed-Process (Join-Path $install 'Uninstall.exe') @('/S') 90000
    $until = (Get-Date).AddSeconds(30)
    while ((Test-Path -LiteralPath $install) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 200 }
    if (Test-Path -LiteralPath $install) { throw 'Offline uninstall left application files' }
    if (Get-NetFirewallRule -Group 'CaptionFlow Offline' -ErrorAction SilentlyContinue) { throw 'Offline uninstall left firewall rules' }
    if (-not (Test-Path -LiteralPath (Join-Path $data 'preserve.txt'))) { throw 'Offline uninstall removed user data' }
    @{ installer=$true; effective_firewall_rules=$true; public_tcp_blocked=$true; local_inference=$true; uninstall=$true } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Directory 'offline-acceptance.json')
} finally {
    if (Test-Path -LiteralPath (Join-Path $install 'offline-firewall.ps1')) {
        & $powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $install 'offline-firewall.ps1') -Action Remove
    }
    foreach ($profile in $profiles) { Set-NetFirewallProfile -Name $profile.Name -Enabled $profile.Enabled }
}
