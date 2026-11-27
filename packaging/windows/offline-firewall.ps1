param(
    [Parameter(Mandatory=$true)][ValidateSet('Install','Verify','Remove')][string]$Action
)
$ErrorActionPreference = 'Stop'
# IPv4 loopback carries the connection to the local llama-server.
$remote = @(
    '0.0.0.0/2', '64.0.0.0/3', '96.0.0.0/4', '112.0.0.0/5'
    '120.0.0.0/6', '124.0.0.0/7', '126.0.0.0/8', '128.0.0.0/1'
    '::/1', '8000::/1'
)
$hasher = [Security.Cryptography.SHA256]::Create()
$programs = @(
    Get-Item -LiteralPath (Join-Path $PSScriptRoot 'CaptionFlowGPUI.exe')
    Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'python') -Recurse -Filter '*.exe' -File
    Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'portable/data/runtimes') -Recurse -Filter '*.exe' -File
)
$rules = foreach ($program in $programs) {
    $key = [BitConverter]::ToString($hasher.ComputeHash([Text.Encoding]::UTF8.GetBytes($program.FullName.ToLowerInvariant()))).Replace('-', '')
    foreach ($direction in @('Inbound','Outbound')) {
        @{ Name = "CaptionFlowOffline-$key-$direction"; Program = $program.FullName; Direction = $direction }
    }
}
$hasher.Dispose()

function Normalize-Addresses($addresses) {
    foreach ($address in $addresses) {
        $network, $prefix = $address -split '/', 2
        if ($prefix -like '*.*') {
            $bits = ([IPAddress]$prefix).GetAddressBytes() | ForEach-Object { [Convert]::ToString($_, 2) }
            $prefix = ($bits -join '' -replace '0', '').Length
        }
        "$([IPAddress]$network)/$prefix"
    }
}

function Check-Policy {
    foreach ($profile in Get-NetFirewallProfile -PolicyStore ActiveStore) {
        if ($profile.Enabled -ne 'True' -or $profile.AllowLocalFirewallRules -eq 'False' -or
            @($profile.DisabledInterfaceAliases | Where-Object { $_ -and $_ -ne 'NotConfigured' }).Count) {
            throw "Windows Firewall profile $($profile.Name) must be enabled and apply local rules on every interface."
        }
    }
    $active = @{}
    Get-NetFirewallRule -Group 'CaptionFlow Offline' -PolicyStore ActiveStore |
        ForEach-Object { $active[$_.Name] = $_ }
    foreach ($expected in $rules) {
        $rule = $active[$expected.Name]
        if (-not $rule -or $rule.Action -ne 'Block' -or $rule.Enabled -ne 'True' -or $rule.Profile -ne 'Any' -or
            $rule.Direction -ne $expected.Direction -or
            ($rule | Get-NetFirewallApplicationFilter).Program -ine $expected.Program -or
            ($rule | Get-NetFirewallPortFilter).Protocol -notin @('Any', 256)) {
            throw "Effective firewall policy does not protect $($expected.Program)."
        }
        $actual = ($rule | Get-NetFirewallAddressFilter).RemoteAddress
        if (Compare-Object (Normalize-Addresses $actual) (Normalize-Addresses $remote)) {
            throw "Unexpected remote addresses for $($expected.Program): $($actual -join ', ')."
        }
    }
}

function Remove-Rules {
    $names = $rules.Name
    Get-NetFirewallRule -Group 'CaptionFlow Offline' -PolicyStore PersistentStore -ErrorAction SilentlyContinue |
        Where-Object Name -in $names | Remove-NetFirewallRule
}

try {
    switch ($Action) {
        Install {
            $defaults = @{ Group = 'CaptionFlow Offline'; Action = 'Block'; Enabled = 'True'; Profile = 'Any'; RemoteAddress = $remote }
            Remove-Rules
            foreach ($expected in $rules) {
                $label = "CaptionFlow Offline ($([IO.Path]::GetFileName($expected.Program)) $($expected.Direction))"
                New-NetFirewallRule @expected @defaults -DisplayName $label | Out-Null
            }
            Check-Policy
        }
        Verify { Check-Policy }
        Remove { Remove-Rules }
    }
} catch {
    if ($Action -eq 'Install') { Remove-Rules }
    $_ | Format-List * -Force | Out-String | Write-Host
    exit 1
}
