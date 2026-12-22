# Installs the IPA Installer window for the current user, or removes it with -Remove.
# Run it from the unpacked build folder, in a normal terminal (no administrator rights needed).
param([switch]$Remove)
$ErrorActionPreference = 'Stop'

$dir = Join-Path $env:LOCALAPPDATA 'Programs\IPA Installer'
$exe = Join-Path $dir 'IPA Installer.exe'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'IPA Installer.lnk'
# A second shortcut beside the IPAs, for those who keep them in Downloads\IPAs.
$ipas = Join-Path $env:USERPROFILE 'Downloads\IPAs'
$beside = Join-Path $ipas 'IPA Installer.lnk'
$run = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$alerts = 'HKCU:\Software\Classes\AppUserModelId\IpaInstaller.App'
$files = 'IPA Installer.exe', 'ipa-installer.exe', 'icon.ico'

if (-not $Remove) {
    foreach ($line in Get-Content (Join-Path $PSScriptRoot 'SHA256SUMS')) {
        $hash, $name = $line -split '  ', 2
        if ((Get-FileHash (Join-Path $PSScriptRoot $name) -Algorithm SHA256).Hash -ne $hash) { throw "$name is damaged" }
    }
}

# Ask a running copy to quit. It finishes a renewal first.
$running = Get-Process -Name 'IPA Installer' -ErrorAction SilentlyContinue | Where-Object Path -eq $exe
if ($running) {
    Write-Host 'Waiting for the running copy to finish...'
    & $exe --quit
    if (-not $running.WaitForExit(300000)) { throw 'IPA Installer is still busy. Try again later.' }
}

if ($Remove) {
    Remove-ItemProperty $run 'IPA Installer' -ErrorAction SilentlyContinue
    if (Test-Path $alerts) { Remove-Item $alerts -Recurse }
    foreach ($path in $shortcut, $beside) { if (Test-Path $path) { Remove-Item $path } }
    if (Test-Path $dir) { Remove-Item $dir -Recurse }
    Write-Host 'Removed. The sign-in and saved apps stay in %LOCALAPPDATA%\IpaInstaller.'
    return
}

New-Item -ItemType Directory -Force $dir | Out-Null
foreach ($name in $files) { Copy-Item (Join-Path $PSScriptRoot $name) $dir -Force }

$shell = New-Object -ComObject WScript.Shell
foreach ($path in $shortcut, $beside) {
    if (-not (Test-Path (Split-Path $path))) { continue }
    $link = $shell.CreateShortcut($path)
    $link.TargetPath = $exe
    $link.IconLocation = Join-Path $dir 'icon.ico'
    $link.Save()
}

# Start with Windows, in the background, so renewal keeps running.
Set-ItemProperty $run 'IPA Installer' "`"$exe`" --background"
# The name and icon Windows shows on alerts.
New-Item $alerts -Force | Out-Null
Set-ItemProperty $alerts 'DisplayName' 'IPA Installer'
Set-ItemProperty $alerts 'IconUri' (Join-Path $dir 'icon.ico')

Start-Process $exe
Write-Host 'Installed. IPA Installer is in the Start menu and starts with Windows.'
