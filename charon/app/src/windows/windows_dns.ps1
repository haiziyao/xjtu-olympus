# Dot-sourced by the elevated helper. Its durable journal owns the token.
function Get-CharonDnsTag([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ip = [ipaddress]$Address
    if ($ip.ToString() -ne $Address -or $Address -notmatch '^127\.' -or
        $Address -in @('127.0.0.0','127.0.0.1','127.255.255.255') -or
        $Token -eq [guid]::Empty -or !$Domains -or
        @($Domains | Sort-Object -Unique).Count -ne $Domains.Count) {
        throw 'Invalid Charon DNS session'
    }
    foreach ($domain in $Domains) {
        if ($domain -ne '.hub.xjtu.cn' -and $domain -cnotmatch '\A[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.hub\.xjtu\.cn\z') {
            throw 'Invalid Charon DNS namespace'
        }
    }
    return "Charon-DNS-$Token"
}

function Remove-CharonDns([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ErrorActionPreference = 'Stop'
    $tag = Get-CharonDnsTag $Address $Domains $Token
    $failed = @()
    foreach ($rule in @(Get-DnsClientNrptRule)) {
        if ($rule.Comment -ne $tag) { continue }
        $name = [string](@($rule.Namespace)[0])
        if (@($rule.Namespace).Count -ne 1 -or ($name.TrimEnd('.')) -notin $Domains -or
            $rule.DisplayName -ne ("Charon " + $name.TrimEnd('.')) -or
            @($rule.NameServers).Count -ne 1 -or $Address -notin $rule.NameServers) {
            $failed += 'Changed NRPT rule retained'
            continue
        }
        try {
            Remove-DnsClientNrptRule -Name $rule.Name -Force -ErrorAction Stop
        } catch { $failed += $_.Exception.Message }
    }
    if ($failed.Count) { throw ($failed -join '; ') }
}

# Called only while holding the machine-wide mutex, after journal recovery.
# Never migrate an effective policy or a generic loopback entry.
function Test-CharonOwnedRule($rule) {
    if (@($rule.Namespace).Count -ne 1 -or @($rule.NameServers).Count -ne 1 -or
        $rule.DnsSecValidationRequired -or $rule.DnsSecQueryIPsecRequired -or
        $rule.DirectAccessEnabled -or $rule.DirectAccessQueryIPsecRequired -or
        $rule.DnsSecQueryIPsecEncryptionRequired) { return $false }
    $ns = ([string](@($rule.Namespace)[0])).TrimEnd('.')
    $ip = [string](@($rule.NameServers)[0])
    $uuid = [guid]::Empty
    if (![guid]::TryParse($rule.Name, [ref]$uuid) -or $uuid -eq [guid]::Empty) { return $false }
    if ($rule.Comment -ceq 'Managed by XJTU-Olympus Charon') {
        return (!$rule.DisplayName -and $ns -in @('hub.xjtu.cn','.hub.xjtu.cn') -and
            $ip -match '^127\.0\.254\.([1-9][0-9]{0,2})$' -and [int]$Matches[1] -le 254)
    }
    if (!($rule.Comment -cmatch '^Charon-DNS-([0-9a-f-]{36})$') -or
        ![guid]::TryParseExact($Matches[1], 'D', [ref]$uuid) -or $uuid -eq [guid]::Empty -or
        $rule.DisplayName -cne "Charon $ns" -or
        !($ip -match '^127\.0\.0\.([1-9][0-9]{0,2})$') -or [int]$Matches[1] -notin (2..254)) { return $false }
    return ($ns -eq '.hub.xjtu.cn' -or $ns -in @('welcome.hub.xjtu.cn','chat.hub.xjtu.cn','openlife.hub.xjtu.cn'))
}

# A wildcard DNS socket (VPN, virtualization, etc.) is not proof of an
# active Charon session. Never stop any listener, even on a stale rule's IP.
function Test-CharonListener($Socket, $Ip, $AppPid) {
    if ($Socket.LocalAddress -ne $Ip -or $Socket.OwningProcess -eq $AppPid) { return $false }
    $proc = Get-Process -Id $Socket.OwningProcess -ErrorAction SilentlyContinue
    return ($proc.ProcessName -in @('charon','charon-app','charon-gui','charon-desktop'))
}

function Repair-CharonDns([int]$AppPid) {
    $stale = @(Get-DnsClientNrptRule | Where-Object { Test-CharonOwnedRule $_ })
    if (!$stale.Count) { return 0 }
    $listeners = @(Get-NetUDPEndpoint -ErrorAction Stop | Where-Object LocalPort -eq 53)
    foreach ($rule in $stale) {
        $ip = [string](@($rule.NameServers)[0])
        foreach ($socket in $listeners) {
            if (Test-CharonListener $socket $ip $AppPid) { return 39 }
        }
    }
    foreach ($rule in $stale) {
        $current = Get-DnsClientNrptRule -Name $rule.Name -ErrorAction Stop
        if (!(Test-CharonOwnedRule $current) -or $current.Comment -cne $rule.Comment -or
            [string]$current.Namespace -cne [string]$rule.Namespace -or
            [string]$current.NameServers -cne [string]$rule.NameServers) { return 38 }
        Remove-DnsClientNrptRule -Name $rule.Name -Force -ErrorAction Stop
    }
    return 0
}

function Test-CharonDns([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ErrorActionPreference = 'Stop'
    $null = Get-CharonDnsTag $Address $Domains $Token
    foreach ($cmd in 'Get-DnsClientNrptRule','Add-DnsClientNrptRule','Remove-DnsClientNrptRule') {
        if (!(Get-Command $cmd -ErrorAction SilentlyContinue)) { return 31 }
    }

    # Do not replace entries in hosts. Existing exact mappings take precedence
    # over NRPT. Check aliases too, without logging unrelated local names.
    $file = Join-Path ([Environment]::SystemDirectory) 'drivers\etc\hosts'
    if ([IO.File]::Exists($file)) {
        foreach ($line in [IO.File]::ReadLines($file)) {
            $fields = $line.Split('#')[0].Trim() -split '\s+'
            foreach ($alias in @($fields | Select-Object -Skip 1)) {
                $key = $alias.TrimEnd('.').ToLowerInvariant()
                if ($key -eq 'hub.xjtu.cn' -or $key.EndsWith('.hub.xjtu.cn')) {
                    $i = [array]::IndexOf($Domains,$key)
                    if ($i -ge 0 -and $i -lt 3) { return (50 + $i) }
                    return 53
                }
            }
        }
    }

    $rules = @(Get-DnsClientNrptRule)
    if (Get-Command Get-DnsClientNrptPolicy -ErrorAction SilentlyContinue) {
        $rules += @(Get-DnsClientNrptPolicy -Effective)
    }
    foreach ($rule in $rules) {
        foreach ($ns in $rule.Namespace) {
            $key = ([string]$ns).Trim().TrimEnd('.').ToLowerInvariant()
            # Reserve the entire namespace, including services not yet registered.
            if ($key -eq 'hub.xjtu.cn' -or $key.EndsWith('.hub.xjtu.cn')) {
                $i = [array]::IndexOf($Domains,$key)
                if ($i -ge 0 -and $i -lt 3) { return (35 + $i) }
                if ($key -eq '.hub.xjtu.cn') { return 43 }
                if ($key -eq 'hub.xjtu.cn') { return 44 }
                return 38
            }
            if ((!$key -or $key -in @('.xjtu.cn','.cn')) -and
                ($rule.DnsSecValidationRequired -or $rule.DnsSecQueryIPsecRequired -or
                $rule.DirectAccessQueryIPsecRequired -or $rule.DnsSecQueryIPsecEncryptionRequired)) {
                return 34
            }
        }
    }
    return 0
}

function Install-CharonDns([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ErrorActionPreference = 'Stop'
    $tag = Get-CharonDnsTag $Address $Domains $Token
    # A leading dot selects an NRPT suffix rule. Only the local responder
    # decides whether a service is currently registered and healthy.
    Add-DnsClientNrptRule -Namespace '.hub.xjtu.cn' -NameServers $Address -Comment $tag -DisplayName 'Charon .hub.xjtu.cn' -Confirm:$false
}
