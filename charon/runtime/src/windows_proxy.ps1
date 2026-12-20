# Current-user, manual WinINET proxy only. Never touch ProxyServer, ProxyEnable,
# PAC, WinHTTP or a connection profile. Caller serializes sessions and invokes
# Remove both on startup recovery and in its watchdog's finally block.
function Read-CharonOverride($Key) {
    $raw = $Key.GetValue('ProxyOverride', $null, [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
    if ($null -ne $raw -and $Key.GetValueKind('ProxyOverride') -ne 'String') {
        throw 'Unsupported ProxyOverride registry type'
    }
    return $raw
}

function Sync-CharonOverride {
    if (-not ('Charon.WinInet' -as [type])) {
        Add-Type -Namespace Charon -Name WinInet -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("wininet.dll", EntryPoint="InternetSetOptionW", SetLastError=true)]
public static extern bool SetOption(System.IntPtr handle, int option, System.IntPtr buffer, int length);
'@ -ErrorAction Stop
    }
    foreach ($option in 39, 37) { # SETTINGS_CHANGED, REFRESH
        if (-not [Charon.WinInet]::SetOption([IntPtr]::Zero, $option, [IntPtr]::Zero, 0)) {
            throw "WinINET proxy notification failed ($option)"
        }
    }
}

function Write-CharonOverride($Key, $Before, $After) {
    if (-not [object]::Equals($Before, (Read-CharonOverride $Key))) {
        throw 'Proxy exceptions changed concurrently'
    }
    if ($null -eq $After) {
        $Key.DeleteValue('ProxyOverride', $false)
    } else {
        $Key.SetValue('ProxyOverride', $After, [Microsoft.Win32.RegistryValueKind]::String)
    }
    if (-not [object]::Equals($After, (Read-CharonOverride $Key))) {
        throw 'Proxy exceptions verification failed'
    }
}

function Assert-CharonProxyDomains([string[]]$Domains) {
    foreach ($name in $Domains) {
        if ($name -cnotin @('welcome.hub.xjtu.cn','chat.hub.xjtu.cn','openlife.hub.xjtu.cn')) {
            throw 'Unexpected proxy bypass domain'
        }
    }
}

function Install-CharonProxy([string[]]$Domains, [string]$StatePath) {
    $ErrorActionPreference = 'Stop'
    Assert-CharonProxyDomains $Domains
    if ([IO.File]::Exists($StatePath)) { throw 'Recover previous proxy state first' }
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Internet Settings', $true)
    if ($null -eq $key) { return }
    try {
        if ($key.GetValue('ProxyEnable', 0) -ne 1) { return }
        $before = Read-CharonOverride $key
        $existing = @(([string]$before -split ';') | ForEach-Object { $_.Trim().TrimEnd('.') })
        $added = @($Domains | Sort-Object -Unique | Where-Object { $_ -notin $existing })
        if (!$added.Count) { return }
        # Write ahead, recording only owned names and whether the value was absent.
        $state = @{version=1; absent=($null -eq $before); added=$added} | ConvertTo-Json -Compress
        $tmp = $StatePath + '.' + [guid]::NewGuid().ToString('N')
        try {
            [IO.File]::WriteAllText($tmp, $state)
            [IO.File]::Move($tmp, $StatePath)
        } finally { [IO.File]::Delete($tmp) }
        $after = $added -join ';'
        if ($before) { $after = $before + ';' + $after }
        Write-CharonOverride $key $before $after
        Sync-CharonOverride
    } finally { $key.Dispose() }
}

function Remove-CharonProxy([string[]]$Domains, [string]$StatePath) {
    $ErrorActionPreference = 'Stop'
    if (![IO.File]::Exists($StatePath)) { return }
    $state = [IO.File]::ReadAllText($StatePath) | ConvertFrom-Json
    if ($state.version -ne 1 -or $state.absent -isnot [bool] -or
        $state.added -isnot [array] -or $state.added.Count -notin 1,2,3) {
        throw 'Invalid proxy recovery record'
    }
    Assert-CharonProxyDomains $state.added
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Software\Microsoft\Windows\CurrentVersion\Internet Settings', $true)
    if ($null -eq $key) { throw 'Cannot open proxy settings for recovery' }
    try {
        $before = Read-CharonOverride $key
        # Merge into the current list rather than replacing concurrent edits.
        $items = [Collections.Generic.List[string]]::new()
        $items.AddRange([string[]]([string]$before -split ';'))
        $count = $items.Count
        foreach ($name in $state.added) { [void]$items.Remove($name) }
        if ($items.Count -ne $count) {
            $after = $items -join ';'
            if (!$items.Count -and $state.absent) { $after = $null }
            Write-CharonOverride $key $before $after
        }
        Sync-CharonOverride
        [IO.File]::Delete($StatePath)
    } finally { $key.Dispose() }
}
