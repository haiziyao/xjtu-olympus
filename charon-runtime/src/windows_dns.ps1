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
        if (@($rule.Namespace).Count -ne 1 -or $name -notin $Domains -or
            $rule.DisplayName -ne "Charon $name" -or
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

function Install-CharonDns([string]$Address, [string[]]$Domains, [guid]$Token) {
    $ErrorActionPreference = 'Stop'
    $tag = Get-CharonDnsTag $Address $Domains $Token
    # Check both local rules and effective policy (including group policy).
    $rules = @(Get-DnsClientNrptRule) + @(Get-DnsClientNrptPolicy -Effective)
    foreach ($rule in $rules) {
        foreach ($ns in $rule.Namespace) {
            $key = ([string]$ns).TrimEnd('.').ToLowerInvariant()
            foreach ($domain in $Domains) {
                if (!$key -or $key -eq $domain -or
                    ($key.StartsWith('.') -and $domain.ToLowerInvariant().EndsWith($key))) {
                    throw "Existing NRPT policy covers $domain"
                }
            }
        }
    }

    try {
        foreach ($domain in $Domains) {
            Add-DnsClientNrptRule -Namespace $domain -NameServers $Address -Comment $tag -DisplayName "Charon $domain" -Confirm:$false
        }
        # A domain policy can silently suppress all local NRPT settings.
        for ($attempt = 0; $attempt -lt 20; $attempt++) {
            $policy = @(Get-DnsClientNrptPolicy -Effective)
            $ready = $true
            foreach ($domain in $Domains) {
                $found = @($policy | Where-Object { $domain -in $_.Namespace })
                if ($found.Count -ne 1 -or @($found[0].NameServers).Count -ne 1 -or
                    $Address -notin $found[0].NameServers) {
                    $ready = $false
                    break
                }
            }
            if ($ready) { return }
            Start-Sleep -Milliseconds 250
        }
        throw 'Charon NRPT policy did not take effect'
    } catch {
        $reason = $_.Exception.Message
        try { Remove-CharonDns $Address $Domains $Token }
        catch { throw "$reason. DNS rollback failed: $($_.Exception.Message)" }
        throw $reason
    }
}
