$ErrorActionPreference = 'Stop'
$journal = 'HKLM:\SOFTWARE\XJTU-Olympus\CharonBrowser'
$mutex = [Threading.Mutex]::new($false,'Global\XjtuCharonBrowserAdminV1')
try { $locked = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
if (!$locked) { exit 21 }

function Undo-Session {
    if (!(Test-Path $journal)) { return }
    $json = (Get-Item $journal).GetValue('Session')
    if (!$json) { return }
    $record = $json | ConvertFrom-Json
    $failed = $false
    try {
        Remove-CharonDns -Address $record.ip -Domains $record.hosts -Token $record.id
    } catch { $failed = $true }
    foreach ($entry in $store.Certificates.Find('FindByThumbprint',$record.thumb,$false)) {
        if ([Convert]::ToBase64String($entry.RawData) -ne $record.der) { throw 'Certificate changed' }
        $store.Remove($entry)
    }
    if ($failed) { throw 'NRPT cleanup failed' }
    Remove-ItemProperty -Path $journal -Name Session
}
$store = [Security.Cryptography.X509Certificates.X509Store]::new('Root','LocalMachine')
$code = 22
$owned = $false
try {
    $owner = [Diagnostics.Process]::GetProcessById($ownerId)
    $stop = [Threading.EventWaitHandle]::OpenExisting("Local\CharonStop-$token")
    $ready = [Threading.EventWaitHandle]::OpenExisting("Local\CharonReady-$token")
    $store.Open('ReadWrite')
    Undo-Session
    if ($stop.WaitOne(0) -or $owner.HasExited) { exit 0 }
    $code = 32
    $check = Test-CharonDns $address $domains $token
    if ($check -in @(35,36,37,38,43,44)) {
        $check = Repair-CharonDns $appPid $address
        if (!$check) {
            # Effective policy can lag behind a successful local removal.
            for ($i=0; $i -lt 5; $i++) {
                if ($i) { Start-Sleep -Milliseconds 300 }
                $check = Test-CharonDns $address $domains $token
                if (!$check) { break }
            }
        }
    }
    if ($check -ne 0) { $code = $check; throw 'DNS preflight failed' }
    $code = 23
    $leaf = [Security.Cryptography.X509Certificates.X509Certificate2]::new([Convert]::FromBase64String($der))
    # The complete SAN must be one DNSName: *.hub.xjtu.cn. Check its DER
    # directly so localized certificate formatting cannot broaden the scope.
    $san = @($leaf.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.17' })
    $expected = [byte[]](@(0x30,0x0f,0x82,0x0d) + [Text.Encoding]::ASCII.GetBytes('*.hub.xjtu.cn'))
    if ($san.Count -ne 1 -or [Convert]::ToBase64String($san[0].RawData) -cne [Convert]::ToBase64String($expected)) {
        throw 'Invalid Charon leaf namespace'
    }
    $basic = @($leaf.Extensions | Where-Object { $_.Oid.Value -eq '2.5.29.19' })
    if ($basic.Count -ne 1 -or $basic[0].CertificateAuthority -or $leaf.HasPrivateKey -or
        $leaf.NotAfter -gt (Get-Date).AddHours(25) -or
        $store.Certificates.Find('FindByThumbprint',$leaf.Thumbprint,$false).Count) { throw 'Invalid leaf' }
    if (!(Test-Path $journal)) { New-Item $journal -Force | Out-Null }
    $record = @{id=$token; ip=$address; hosts=@('.hub.xjtu.cn'); thumb=$leaf.Thumbprint; der=$der} | ConvertTo-Json -Compress
    Set-ItemProperty -Path $journal -Name Session -Value $record -Type String
    $owned = $true
    $store.Add($leaf)
    $code = 33
    Install-CharonDns -Address $address -Domains $domains -Token $token
    [void]$ready.Set()
    $code = 0
    while (!$owner.HasExited -and !$stop.WaitOne(500)) {}
} catch {
    if ($env:GITHUB_ACTIONS) { Write-Warning $_.Exception.Message }
} finally {
    if ($owned) { try { Undo-Session } catch { $code = 22 } }
    $store.Close()
    $mutex.ReleaseMutex()
}
exit $code
