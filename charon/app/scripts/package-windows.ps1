param(
    [string]$Target = 'x86_64-pc-windows-msvc',
    [ValidateSet('release', 'debug')][string]$Profile = 'release'
)
$ErrorActionPreference = 'Stop'
$root = Resolve-Path "$PSScriptRoot/../../.."
$bundle = "$root/target/$Target/$Profile/bundle/nsis"
Push-Location "$root/charon/app"
try {
    $flags = @('bundle', '--ci', '--target', $Target, '--bundles', 'nsis')
    if ($Profile -eq 'debug') { $flags += '--debug' }
    npx.cmd --yes '@tauri-apps/cli@2.13.1' @flags
    if ($LASTEXITCODE) { throw 'NSIS build failed' }
} finally { Pop-Location }
$packages = @(Get-ChildItem "$bundle/*-setup.exe")
if ($packages.Count -ne 1) { throw 'Expected one x64 NSIS installer' }
$setup = $packages[0].FullName
if ($env:RUNNER_ENVIRONMENT -eq 'github-hosted') {
    $process = Start-Process $setup -ArgumentList '/S' -Wait -PassThru
    if ($process.ExitCode) { throw 'Silent install failed' }
    $shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Charon.lnk'
    if (!(Test-Path $shortcut)) { throw 'Start menu shortcut missing' }
    $exe = (New-Object -ComObject WScript.Shell).CreateShortcut($shortcut).TargetPath
    $folder = Split-Path $exe
    $uninstaller = Join-Path $folder 'uninstall.exe'
    if (!(Test-Path $exe) -or !(Test-Path $uninstaller)) { throw 'Missing installed executable' }
    Add-Type -AssemblyName System.Drawing
    $icon = [System.Drawing.Icon]::ExtractAssociatedIcon($exe)
    if (!$icon) { throw 'Missing application icon' }
    $icon.Dispose()
    $registry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Charon'
    if (!(Get-ItemProperty $registry).UninstallString) { throw 'Missing uninstall registration' }
    $process = Start-Process $uninstaller -ArgumentList '/S' -Wait -PassThru
    if ($process.ExitCode -or (Test-Path $shortcut) -or (Test-Path $exe) -or (Test-Path $registry)) {
        throw 'Uninstall verification failed'
    }
}
New-Item -ItemType Directory -Force -Path "$root/dist" | Out-Null
Copy-Item $setup "$root/dist/Charon-Windows-x64-Setup.exe"
