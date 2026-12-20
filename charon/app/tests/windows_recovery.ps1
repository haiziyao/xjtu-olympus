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
    if ((Repair-CharonDns $PID $address) -ne 0 -or !(Get-DnsClientNrptRule -Name $external.Name)) { throw 'Foreign rule changed' }
} finally { Remove-DnsClientNrptRule -Name $external.Name -Force }
foreach ($ns in '.hub.xjtu.cn','hub.xjtu.cn') {
    Add-DnsClientNrptRule -Namespace $ns -NameServers $old -Comment $legacy
}
Add-DnsClientNrptRule -Namespace 'welcome.hub.xjtu.cn' -NameServers $address -Comment "Charon-DNS-$id" -DisplayName 'Charon welcome.hub.xjtu.cn'
$check = Test-CharonDns $address $names $id
if ($check -notin @(38,43,44)) { throw "Expected old NRPT conflict, got $check" }
$owned = @(Get-DnsClientNrptRule | Where-Object { Test-CharonOwnedRule $_ })
if ($owned.Count -ne 3) { throw "Expected 3 recognized legacy entries, got $($owned.Count)" }
$listener = [Net.Sockets.UdpClient]::new([Net.IPEndPoint]::new([ipaddress]$old,53))
try {
    if ((Repair-CharonDns $PID $address) -ne 39) { throw 'An active legacy session was not protected' }
} finally { $listener.Close() }
# Leave the three stale entries in place. The real elevated watchdog must
# recover all of them before the live DNS/HTTPS roundtrip can succeed.
Write-Host "Reproduced NRPT conflict ($check), protected external and active rules"
