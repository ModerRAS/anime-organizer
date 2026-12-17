; anime-organizer Inno Setup script
; Build with installer/build.ps1 (supplies the preprocessor defines below).

#ifndef AppVersion
  #define AppVersion "1.0.0"
#endif
#ifndef FileVersion
  #define FileVersion "1.0.0.0"
#endif
#ifndef SourceDir
  #define SourceDir "..\target\release"
#endif
#ifndef OutputDir
  #define OutputDir "output"
#endif
#ifndef SetupIconFile
  #define SetupIconFile "..\assets\win\aniorg.ico"
#endif

[Setup]
AppId={{8C4D2F7A-4B6E-4F38-9A0B-6F1D0E2C7A11}
AppName=anime-organizer
AppVersion={#AppVersion}
AppVerName=anime-organizer {#AppVersion}
AppPublisher=ModerRAS
AppPublisherURL=https://github.com/ModerRAS/anime-organizer
AppSupportURL=https://github.com/ModerRAS/anime-organizer/issues
AppUpdatesURL=https://github.com/ModerRAS/anime-organizer/releases
DefaultDirName={localappdata}\Programs\anime-organizer
DefaultGroupName=anime-organizer
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir={#OutputDir}
OutputBaseFilename=aniorg-setup-{#AppVersion}-x64
SetupIconFile={#SetupIconFile}
UninstallDisplayIcon={app}\aniorg-tray.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
VersionInfoVersion={#FileVersion}
VersionInfoProductVersion={#FileVersion}
VersionInfoProductName=anime-organizer
VersionInfoDescription=anime-organizer installer
CloseApplications=no
RestartApplications=no

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "autostart"; Description: "Start anime-organizer when I sign in"; GroupDescription: "Startup options:"; Flags: checkedonce
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Additional shortcuts:"; Flags: unchecked

[Files]
Source: "{#SourceDir}\aniorg.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\aniorg-tray.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#SourceDir}\DirectML.dll"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\anime-organizer"; Filename: "{app}\aniorg-tray.exe"; IconFilename: "{app}\aniorg-tray.exe"
Name: "{group}\Uninstall anime-organizer"; Filename: "{uninstallexe}"
Name: "{autodesktop}\anime-organizer"; Filename: "{app}\aniorg-tray.exe"; IconFilename: "{app}\aniorg-tray.exe"; Tasks: desktopicon

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "AnimeOrganizerTray"; ValueData: """{app}\aniorg-tray.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
Filename: "{app}\aniorg-tray.exe"; Description: "Launch anime-organizer"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{app}\aniorg-tray.exe"; Parameters: "--stop"; Flags: runhidden; RunOnceId: "StopAniorgTray"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
  TrayExe: String;
begin
  Result := '';
  TrayExe := ExpandConstant('{app}\aniorg-tray.exe');
  if FileExists(TrayExe) then
  begin
    if not Exec(TrayExe, '--stop', '', SW_HIDE, ewWaitUntilTerminated, ResultCode) then
    begin
      Result := 'Unable to stop the running anime-organizer tray app. Please exit it and try again.';
      exit;
    end;
    if ResultCode <> 0 then
      Result := 'anime-organizer is running with an active task. Wait for the task to finish or cancel it in the WebUI, then exit the tray app and try again.';
  end;
end;