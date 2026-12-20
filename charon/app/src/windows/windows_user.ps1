$ErrorActionPreference = 'Stop'
$token = [guid]::NewGuid().ToString()
$stop = [Threading.EventWaitHandle]::new($false,'ManualReset',"Local\CharonStop-$token")
$ready = [Threading.EventWaitHandle]::new($false,'ManualReset',"Local\CharonReady-$token")
$state = Join-Path $env:USERPROFILE '.config\xjtu-olympus\browser-proxy.json'
$mutex = [Threading.Mutex]::new($false,'Local\XjtuCharonBrowserUserV1')
try { $locked = $mutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $locked = $true }
if (!$locked) { exit 21 }
$code = 25
$admin = $null
try {
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($state))
    Remove-CharonProxy -Domains $domains -StatePath $state
    $script = "`$ownerId=$PID;`$token='$token';" + $payload
    $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($script))
    if ($encoded.Length -gt 32000) { throw 'Helper too large' }
    $code = 26
    $admin = Start-Process -FilePath "$PSHOME\powershell.exe" -ArgumentList @('-NoLogo','-NoProfile','-NonInteractive','-EncodedCommand',$encoded) -Verb RunAs -WindowStyle Hidden -PassThru
    $code = 27
    $read = [Console]::OpenStandardInput().ReadAsync([byte[]]::new(1),0,1)
    while (!$ready.WaitOne(200)) {
        if ($admin.HasExited -or $read.IsCompleted) { throw 'Stopped' }
    }
    $code = 25
    Install-CharonProxy -Domains $domains -StatePath $state
    $code = 28
    foreach ($name in $domains) {
        $code = 40 + [array]::IndexOf($domains,$name)
        $ok = $false
        for ($i=0; $i -lt 20; $i++) {
            try {
                $ips = @([Net.Dns]::GetHostAddresses($name))
                if ($ips.Count -eq 1 -and $ips[0].ToString() -eq $address) { $ok = $true; break }
            } catch {}
            if ($read.IsCompleted -or $admin.HasExited) { throw 'Stopped' }
            Start-Sleep -Milliseconds 300
        }
        if (!$ok) { throw 'DNS check failed' }
    }
    $code = 29
    $request = [Net.HttpWebRequest]::Create("https://$($domains[0])/")
    $request.Timeout = 20000
    $request.AllowAutoRedirect = $false
    # An API-only service may legitimately return 401/404 for GET /.
    # Require a TLS-verified HTTP response from this exact session.
    try { $response = $request.GetResponse() }
    catch {
        # Windows PowerShell may wrap the HTTP failure in MethodInvocationException.
        $failure = $_.Exception
        while ($failure -isnot [Net.WebException] -and $failure.InnerException) {
            $failure = $failure.InnerException
        }
        if ($failure -isnot [Net.WebException] -or !$failure.Response) { throw }
        $response = $failure.Response
    }
    try {
        if ([Convert]::ToBase64String($request.ServicePoint.Certificate.GetRawCertData()) -cne $der) { throw 'Wrong endpoint' }
    } finally { $response.Dispose() }
    [Console]::Out.WriteLine('READY')
    [Console]::Out.Flush()
    while (!$read.IsCompleted -and !$admin.HasExited) { Start-Sleep -Milliseconds 250 }
    $code = 0
} catch {
    if ($env:GITHUB_ACTIONS) { [Console]::Error.WriteLine($_.Exception.Message) }
} finally {
    [void]$stop.Set()
    try { Remove-CharonProxy -Domains $domains -StatePath $state } catch { $code = 22 }
    if ($admin) {
        if (!$admin.WaitForExit(20000)) { $code = 22 }
        elseif ($admin.ExitCode -ne 0) { $code = $admin.ExitCode }
    }
    $mutex.ReleaseMutex()
}
exit $code
