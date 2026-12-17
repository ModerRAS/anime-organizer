param(
    [string]$OutputDir = (Join-Path $PSScriptRoot 'output')
)

$ErrorActionPreference = 'Stop'

$exe = Get-ChildItem -LiteralPath $OutputDir -Filter 'aniorg-setup-*-x64.exe' | Select-Object -First 1 -ExpandProperty FullName
if (-not $exe) { throw 'Installer not found' }
$appDir = Join-Path $env:LOCALAPPDATA 'Programs\anime-organizer'
if (Test-Path -LiteralPath $appDir) {
    throw "Refusing to run installer smoke test because $appDir already exists"
}

$process = Start-Process -FilePath $exe -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/TASKS=autostart') -Wait -PassThru
if ($process.ExitCode -ne 0) { throw "Installer exited with $($process.ExitCode)" }
foreach ($name in @('aniorg.exe', 'aniorg-tray.exe', 'DirectML.dll')) {
    if (-not (Test-Path -LiteralPath (Join-Path $appDir $name))) { throw "Missing installed file: $name" }
}
$run = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name AnimeOrganizerTray -ErrorAction Stop
if ($run.AnimeOrganizerTray -notlike '*aniorg-tray.exe*') { throw 'Autostart registry value missing' }

$uninstaller = Get-ChildItem -LiteralPath $appDir -Filter 'unins*.exe' | Select-Object -First 1 -ExpandProperty FullName
if (-not $uninstaller) { throw 'Uninstaller not found' }
$uninstall = Start-Process -FilePath $uninstaller -ArgumentList @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') -Wait -PassThru
if ($uninstall.ExitCode -ne 0) { throw "Uninstaller exited with $($uninstall.ExitCode)" }
Start-Sleep -Seconds 2
if (Test-Path -LiteralPath (Join-Path $appDir 'aniorg.exe')) { throw 'Uninstaller left application files behind' }
$runAfter = Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run' -Name AnimeOrganizerTray -ErrorAction SilentlyContinue
if ($runAfter) { throw 'Uninstaller left autostart registry value behind' }
Write-Host 'Installer smoke test passed'