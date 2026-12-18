param(
    [Parameter(Mandatory = $true)][string]$AppVersion,
    [string]$BuildNumber = "0",
    [Parameter(Mandatory = $true)][string]$SourceDir,
    [string]$OutputDir = (Join-Path $PSScriptRoot 'output'),
    [string]$InnoCompiler = ""
)

$ErrorActionPreference = 'Stop'

if ($AppVersion -notmatch '^(\d+)\.(\d+)\.(\d+)(?:\+(\d+))?$') {
    throw "Unsupported AppVersion '$AppVersion' (expected MAJOR.MINOR.PATCH or MAJOR.MINOR.PATCH+BUILD)"
}
$major = $Matches[1]
$minor = $Matches[2]
$patch = $Matches[3]
$parsedBuild = if ($Matches[4]) { $Matches[4] } else { '0' }
$build = if ($BuildNumber -and $BuildNumber -ne '0') { $BuildNumber } else { $parsedBuild }
if ($build -notmatch '^\d+$') { throw "BuildNumber '$build' must be numeric" }
$fileVersion = "$major.$minor.$patch.$build"

function Find-InnoCompiler {
    param([string]$Requested)
    if ($Requested) {
        if (-not (Test-Path -LiteralPath $Requested)) { throw "ISCC.exe not found: $Requested" }
        return (Resolve-Path -LiteralPath $Requested).Path
    }
    $command = Get-Command iscc.exe -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $command) { $command = Get-Command iscc -ErrorAction SilentlyContinue | Select-Object -First 1 }
    if ($command) { return $command.Source }
    $candidates = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:ProgramFiles 'Inno Setup 6\ISCC.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe')
    )
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) { return $candidate }
    }
    throw 'Inno Setup 6 (ISCC.exe) was not found. Install it with: choco install innosetup -y'
}

$source = (Resolve-Path -LiteralPath $SourceDir).Path
foreach ($name in @('aniorg.exe', 'aniorg-tray.exe')) {
    $path = Join-Path $source $name
    if (-not (Test-Path -LiteralPath $path)) { throw "Missing build output: $path" }
}
foreach ($name in @('aniorg.exe', 'aniorg-tray.exe')) {
    $info = (Get-Item -LiteralPath (Join-Path $source $name)).VersionInfo
    if ($info.ProductName -ne 'anime-organizer' -or [string]::IsNullOrWhiteSpace($info.FileDescription)) {
        throw "Win32 resources are missing from $name; verify that build.rs links the compiled resource into every binary"
    }
}
$dll = Join-Path $source 'DirectML.dll'
if (-not (Test-Path -LiteralPath $dll)) { throw "Missing build output: $dll" }

$output = [System.IO.Path]::GetFullPath($OutputDir)
New-Item -ItemType Directory -Force -Path $output | Out-Null
$iss = Join-Path $PSScriptRoot 'aniorg.iss'
$iscc = Find-InnoCompiler -Requested $InnoCompiler
$icon = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\assets\win\aniorg.ico')).Path

Write-Host "Building installer $AppVersion (file version $fileVersion) with $iscc"
& $iscc "/DAppVersion=$AppVersion" "/DFileVersion=$fileVersion" "/DSourceDir=$source" "/DOutputDir=$output" "/DSetupIconFile=$icon" $iss
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

$installer = Join-Path $output "aniorg-setup-$AppVersion-x64.exe"
if (-not (Test-Path -LiteralPath $installer)) { throw "Installer was not produced: $installer" }
$hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash.ToLowerInvariant()
$name = Split-Path -Leaf $installer
"$hash  $name" | Out-File -Encoding ascii "$installer.sha256"
Write-Host "Installer: $installer"
Write-Host "SHA256: $hash"
