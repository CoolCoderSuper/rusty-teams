; Build the x64 release first, then run ISCC /DAppVersion=0.9.0 rusty-teams.iss.
#ifndef AppVersion
  #error Supply the workspace version with /DAppVersion=x.y.z
#endif

[Setup]
AppId={{C726D4AE-13D1-4F54-8A22-2D2898D75E5C}
AppName=Rusty Teams
AppVersion={#AppVersion}
VersionInfoVersion={#AppVersion}.0
DefaultDirName={localappdata}\Programs\Rusty Teams
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\teams.exe
OutputDir=..\..\target\installer
OutputBaseFilename=rusty-teams-{#AppVersion}-windows-amd64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
SetupLogging=yes
CloseApplications=yes
RestartApplications=no

[Files]
Source: "..\..\target\release\teams.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\crates\app\assets\icon\teams-fast.ico"; DestDir: "{app}"; DestName: "rusty-teams-orange.ico"; Flags: ignoreversion

[Icons]
Name: "{userprograms}\Rusty Teams"; Filename: "{app}\teams.exe"; IconFilename: "{app}\rusty-teams-orange.ico"

[Run]
Filename: "{app}\teams.exe"; Description: "Launch Rusty Teams"; Flags: nowait postinstall skipifsilent
