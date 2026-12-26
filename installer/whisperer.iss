; Built by GitHub Actions: iscc /DAppVersion=0.1.0 installer\whisperer.iss

#ifndef AppVersion
  #error Pass the version with /DAppVersion=...
#endif

[Setup]
; Identifies the app across versions. Never change it.
AppId={{7B0E5B52-6C0C-4C55-9C0E-0C5B0B8E5A31}
AppName=Whisperer
AppVersion={#AppVersion}
AppPublisher=Phuc To
AppPublisherURL=https://github.com/hiphuctoday/whisperer
AppSupportURL=https://github.com/hiphuctoday/whisperer/issues
; Installs for the current user only, without administrator rights.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Whisperer
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
CloseApplications=yes
WizardStyle=modern
SetupIconFile=..\assets\icon.ico
UninstallDisplayIcon={app}\whisperer.exe
LicenseFile=..\LICENSE
OutputDir=..\dist
OutputBaseFilename=Whisperer-Setup-{#AppVersion}

[Tasks]
Name: desktopicon; Description: "{cm:CreateDesktopIcon}"; Flags: unchecked

[Files]
Source: "..\target\release\whisperer.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"; Flags: ignoreversion
Source: "..\THIRD-PARTY-LICENSES.html"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Whisperer"; Filename: "{app}\whisperer.exe"
Name: "{autodesktop}\Whisperer"; Filename: "{app}\whisperer.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\whisperer.exe"; Description: "{cm:LaunchProgram,Whisperer}"; Flags: nowait postinstall skipifsilent
; The app updates itself with /SILENT /RELAUNCH=1 and expects to be reopened.
Filename: "{app}\whisperer.exe"; Flags: nowait; Check: IsUpdate

[Code]
function IsUpdate: Boolean;
begin
  Result := WizardSilent and (ExpandConstant('{param:RELAUNCH|0}') = '1');
end;

; Uninstalling keeps the sounds and settings in %APPDATA%\whisperer.
