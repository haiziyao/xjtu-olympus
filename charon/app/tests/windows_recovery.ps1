param([string[]]$CargoArgs)
# Isolated hosted runner only. Recreate a pre-journal installation and a
# journal-less beta rule, then check collision safety before the app starts.
$ErrorActionPreference = 'Stop'
if ($env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:RUNNER_OS -ne 'Windows') { throw 'Hosted Windows only' }
. "$PSScriptRoot\..\src\windows\windows_dns.ps1"
$legacy = 'Managed by XJTU-Olympus Charon'
$old = '127.0.254.1'
$id = [guid]::NewGuid()
$names = @('seed.hub.xjtu.cn')
$address = '127.0.0.2'
if ((Test-CharonDns $address $names $id) -ne 0) { throw 'Expected an isolated runner' }
$external = Add-DnsClientNrptRule -Namespace '.hub.xjtu.cn' -NameServers $old -Comment 'Other software' -PassThru
try {
    if ((Test-CharonDns $address $names $id) -ne 43) { throw 'External suffix not detected' }
    if ((Repair-CharonDns $PID) -ne 0 -or !(Get-DnsClientNrptRule -Name $external.Name)) { throw 'Foreign rule changed' }
} finally { Remove-DnsClientNrptRule -Name $external.Name -Force }
foreach ($ns in '.hub.xjtu.cn','hub.xjtu.cn') {
    Add-DnsClientNrptRule -Namespace $ns -NameServers $old -Comment $legacy
}
Add-DnsClientNrptRule -Namespace 'welcome.hub.xjtu.cn' -NameServers $address -Comment "Charon-DNS-$id" -DisplayName 'Charon welcome.hub.xjtu.cn'
$check = Test-CharonDns $address $names $id
if ($check -notin @(38,43,44)) { throw "Expected old NRPT conflict, got $check" }
$owned = @(Get-DnsClientNrptRule | Where-Object { Test-CharonOwnedRule $_ })
if ($owned.Count -ne 3) { throw "Expected 3 recognized legacy entries, got $($owned.Count)" }
# Verify wildcard/own socket exclusion and preserve an actual Charon owner.
& {
    function Get-Process { [pscustomobject]@{ProcessName='charon-gui'} }
    $socket = [pscustomobject]@{LocalAddress='0.0.0.0'; OwningProcess=42}
    foreach ($addr in '0.0.0.0','::',$address) {
        $socket.LocalAddress = $addr
        if (Test-CharonListener $socket $old 43) { throw 'Unrelated DNS socket misidentified' }
    }
    $socket.LocalAddress = $old
    if (Test-CharonListener $socket $old 42) { throw 'Self collision' }
    if (!(Test-CharonListener $socket $old 43)) { throw 'Live Charon listener not protected' }
}
# Keep a real non-Charon process on both an old address and the preferred IP.
# The Rust client must choose a free IP and reclaim its own stale rules only.
$occupied = @()
try {
    foreach ($ip in $old,$address) {
        $occupied += [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new([ipaddress]$ip,53))
    }
    Write-Host "Reproduced stale Charon rules ($check) with occupied UDP 53"
    cargo @CargoArgs windows_browser_roundtrip -- --ignored --nocapture
    if ($LASTEXITCODE) { throw 'Browser integration test failed' }
    foreach ($socket in $occupied) {
        if (!$socket.Client.IsBound) { throw 'Unexpected listener change' }
    }
} finally { foreach ($socket in $occupied) { $socket.Close() } }
