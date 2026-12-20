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
        if ($domain -notin @('openlife.hub.xjtu.cn','welcome.hub.xjtu.cn','chat.hub.xjtu.cn')) {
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
                $i = [array]::IndexOf($Domains,$alias.TrimEnd('.').ToLowerInvariant())
                if ($i -ge 0) { return (50 + $i) }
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
            $i = [array]::IndexOf($Domains,$key)
            if ($i -ge 0) { return (35 + $i) }
            # A suffix or root rule is not an exact collision. Keep it intact.
            # Refuse to override required validation or encryption policies.
            foreach ($domain in $Domains) {
                if ((!$key -or ($key.StartsWith('.') -and $domain.EndsWith($key))) -and
                    ($rule.DnsSecValidationRequired -or $rule.DnsSecQueryIPsecRequired -or
                    $rule.DirectAccessQueryIPsecRequired -or $rule.DnsSecQueryIPsecEncryptionRequired)) {
                    return 34
                }
            }
        }
    }
    return 0
}

function Install-CharonDns([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ErrorActionPreference = 'Stop'
    $tag = Get-CharonDnsTag $Address $Domains $Token
    foreach ($domain in $Domains) {
        Add-DnsClientNrptRule -Namespace $domain -NameServers $Address -Comment $tag -DisplayName "Charon $domain" -Confirm:$false
    }
    # The non-elevated watchdog verifies system resolution for every name and
    # pins the local HTTPS leaf. Effective-policy output varies across editions.
    # The admin journal rolls back partial additions even on this function's error.
}
