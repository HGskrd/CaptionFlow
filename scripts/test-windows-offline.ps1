param(
    [Parameter(Mandatory=$true)][string]$Directory,
    [string]$Evidence,
    [switch]$StandardUser
)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$Directory = (Resolve-Path -LiteralPath $Directory).Path

function Run-Checked([string]$Program, [string[]]$Arguments, [int]$Timeout) {
    $child = Start-Process -FilePath $Program -ArgumentList $Arguments -PassThru
    if (-not $child.WaitForExit($Timeout)) { $child.Kill(); throw "Timed out: $Program" }
    if ($child.ExitCode -ne 0) { throw "$Program exited with code $($child.ExitCode)" }
}

if ($StandardUser) {
    $principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
    if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        throw 'Offline acceptance must run as a standard user'
    }
    # Secondary logon can inherit runneradmin's environment even when it
    # creates and loads a different user's profile and HKCU.
    $sid = $principal.Identity.User.Value
    $profile = Get-ItemPropertyValue -LiteralPath "HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList\$sid" -Name ProfileImagePath
    $env:USERPROFILE = [Environment]::ExpandEnvironmentVariables($profile)
    $env:LOCALAPPDATA = Join-Path $env:USERPROFILE 'AppData/Local'
    $env:APPDATA = Join-Path $env:USERPROFILE 'AppData/Roaming'
    $env:TEMP = Join-Path $env:LOCALAPPDATA 'Temp'
    $env:TMP = $env:TEMP
    New-Item -ItemType Directory -Force -Path $env:TEMP | Out-Null
    Write-Host "Running as $($principal.Identity.Name) in $env:USERPROFILE"
    $install = Join-Path $env:LOCALAPPDATA 'Programs/CaptionFlow Offline'
    $data = Join-Path $env:LOCALAPPDATA 'CaptionFlow Offline'
    try {
        Run-Checked (Join-Path $Directory 'CaptionFlow-Setup-Offline.exe') @('/S') 600000
    } catch {
        Write-Host "Standard user data directory: $env:LOCALAPPDATA"
        Write-Host "Model files visible to standard user: $((Get-ChildItem -LiteralPath (Join-Path $Directory 'models') -File).Count)"
        if (Test-Path -LiteralPath $install) {
            Get-ChildItem -LiteralPath $install -Name | Write-Host
            $models = Join-Path $install 'portable/data/models'
            if (Test-Path -LiteralPath $models) { Get-ChildItem -LiteralPath $models -Name | Write-Host }
            $launcher = Join-Path $install 'CaptionFlowIsolate.exe'
            if (Test-Path -LiteralPath $launcher) { & $launcher --grant $install }
        }
        throw
    }
    if (-not (Test-Path 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\CaptionFlow Offline')) {
        throw 'Missing per-user uninstall entry'
    }
    $env:CAPTIONFLOW_SMOKE_EVIDENCE = Join-Path $Evidence 'offline-gpui.json'
    Run-Checked (Join-Path $install 'CaptionFlowGPUI.exe') @('--smoke-test') 90000
    $smoke = Get-Content -LiteralPath $env:CAPTIONFLOW_SMOKE_EVIDENCE | ConvertFrom-Json
    if (-not $smoke.preview -or -not $smoke.shutdown_received) { throw 'Offline GPUI preview failed' }

    $address = (Resolve-DnsName github.com -Type A | Where-Object IPAddress | Select-Object -First 1).IPAddress
    & (Join-Path $install 'python/python.exe') -B (Join-Path $PSScriptRoot 'check-windows-offline.py') $install $Evidence $address
    if ($LASTEXITCODE -ne 0) { throw 'Isolated speech or translation failed' }
    New-Item -ItemType File -Path (Join-Path $data 'preserve.txt') -Force | Out-Null
    Run-Checked (Join-Path $install 'Uninstall.exe') @('/S') 90000
    $until = (Get-Date).AddSeconds(30)
    while ((Test-Path -LiteralPath $install) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 200 }
    if (Test-Path -LiteralPath $install) { throw 'Offline uninstall left application files' }
    if (-not (Test-Path -LiteralPath (Join-Path $data 'preserve.txt'))) { throw 'Offline uninstall removed user data' }
    @{ standard_user=$true; installer=$true; appcontainer=$true; public_tcp_blocked=$true; local_inference=$true; uninstall=$true } |
        ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Evidence 'offline-acceptance.json')
    exit 0
}

# Create a non-administrator only on the disposable Windows CI runner.
$account = 'CFOffline-' + [Guid]::NewGuid().ToString('N').Substring(0, 8)
$password = ConvertTo-SecureString ('Cf!' + [Guid]::NewGuid().ToString('N') + '-1') -AsPlainText -Force
$user = New-LocalUser -Name $account -Password $password -Description 'CaptionFlow standard-user acceptance'
$work = Join-Path $env:PUBLIC $account
try {
    if ($user.SID -notin (Get-LocalGroupMember -SID 'S-1-5-32-545').SID) {
        Add-LocalGroupMember -SID 'S-1-5-32-545' -Member $user
    }
    New-Item -ItemType Directory -Path $work | Out-Null
    Copy-Item -LiteralPath $PSCommandPath, (Join-Path $PSScriptRoot 'check-windows-offline.py') -Destination $work
    & icacls $work /grant "*$($user.SID):(OI)(CI)(M)" /Q
    if ($LASTEXITCODE -ne 0) { throw 'Cannot grant access to acceptance evidence' }
    & icacls $Directory /grant "*$($user.SID):(OI)(CI)(RX)" /Q
    if ($LASTEXITCODE -ne 0) { throw 'Cannot grant access to offline kit' }
    $credential = [PSCredential]::new(".\$account", $password)
    $arguments = "-NoProfile -NonInteractive -File `"$work\test-windows-offline.ps1`" -Directory `"$Directory`" -Evidence `"$work`" -StandardUser"
    $process = Start-Process -FilePath (Get-Command pwsh).Source -ArgumentList $arguments -Credential $credential -LoadUserProfile -WorkingDirectory $work -PassThru -RedirectStandardOutput (Join-Path $work 'stdout.txt') -RedirectStandardError (Join-Path $work 'stderr.txt')
    if (-not $process.WaitForExit(900000)) { $process.Kill(); throw 'Standard-user acceptance timed out' }
    Get-Content -LiteralPath (Join-Path $work 'stdout.txt'), (Join-Path $work 'stderr.txt') | Write-Host
    if ($process.ExitCode -ne 0) { throw "Standard-user acceptance exited with code $($process.ExitCode)" }
    foreach ($name in @('offline-acceptance.json', 'offline-gpui.json', 'offline-inference.json')) {
        Copy-Item -LiteralPath (Join-Path $work $name) -Destination $Directory
    }
} finally {
    Remove-LocalUser -SID $user.SID
}
