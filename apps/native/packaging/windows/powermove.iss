; Inno Setup script for the Windows installer. apps/native/scripts/package-windows.ps1
; stages the app and compiles this with ISCC, passing:
;   /DAppVersion=x.y.z   /DStageDir=<dist\windows\Powermove>   /DOutputDir=<dist\windows>
;   /DSign (optional)    with /Spm=<command>, signs the installer and uninstaller
;
; Per-user by default (no admin prompt, %LOCALAPPDATA%\Programs\Powermove); the
; dialog lets an administrator install for all users instead. HKA follows that
; choice: HKCU for a per-user install, HKLM for all users.
; .pmv documents and powermove:// links mirror the macOS Info.plist
; (apps/native/packaging/package.py `info`, the production channel).

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z
#endif
#ifndef StageDir
  #error Pass /DStageDir=<staged app folder>
#endif
#ifndef OutputDir
  #define OutputDir "."
#endif

#define AppName "Powermove"
#define AppExe "Powermove.exe"
#define ProgId "Powermove.Project"

[Setup]
; Never change AppId: Windows uses it to find an earlier install to upgrade.
AppId={{6F1D6B2E-4C3A-4F57-9D0B-2B8E5A7C9E41}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppName}
AppPublisherURL=https://trypowermove.com
VersionInfoVersion={#AppVersion}
VersionInfoProductName={#AppName}
DefaultDirName={autopf}\{#AppName}
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
DisableDirPage=auto
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0.17763
ChangesAssociations=yes
CloseApplications=yes
SetupIconFile=powermove.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
OutputDir={#OutputDir}
OutputBaseFilename=Powermove-{#AppVersion}-windows-x64-setup
Compression=lzma2/max
SolidCompression=yes
LZMANumBlockThreads=4
WizardStyle=modern
#ifdef Sign
SignTool=pm
SignedUninstaller=yes
#endif

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#StageDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\powermove.ico"; AppUserModelID: "Powermove.Powermove"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; IconFilename: "{app}\powermove.ico"; Tasks: desktopicon

[Registry]
; .pmv: "Powermove Project", opened by Powermove as its editor.
Root: HKA; Subkey: "Software\Classes\.pmv"; ValueType: string; ValueName: ""; ValueData: "{#ProgId}"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKA; Subkey: "Software\Classes\.pmv"; ValueType: string; ValueName: "Content Type"; ValueData: "application/vnd.powermove.project"; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKA; Subkey: "Software\Classes\.pmv\OpenWithProgids"; ValueType: string; ValueName: "{#ProgId}"; ValueData: ""; Flags: uninsdeletevalue uninsdeletekeyifempty
Root: HKA; Subkey: "Software\Classes\{#ProgId}"; ValueType: string; ValueName: ""; ValueData: "Powermove Project"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\{#ProgId}\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: "{app}\document.ico"
Root: HKA; Subkey: "Software\Classes\{#ProgId}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""
Root: HKA; Subkey: "Software\Classes\MIME\Database\Content Type\application/vnd.powermove.project"; ValueType: string; ValueName: "Extension"; ValueData: ".pmv"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}"; ValueType: string; ValueName: "FriendlyAppName"; ValueData: "{#AppName}"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\SupportedTypes"; ValueType: string; ValueName: ".pmv"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\Applications\{#AppExe}\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""
; powermove:// links.
Root: HKA; Subkey: "Software\Classes\powermove"; ValueType: string; ValueName: ""; ValueData: "URL:Powermove"; Flags: uninsdeletekey
Root: HKA; Subkey: "Software\Classes\powermove"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKA; Subkey: "Software\Classes\powermove\DefaultIcon"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"",0"
Root: HKA; Subkey: "Software\Classes\powermove\shell\open\command"; ValueType: string; ValueName: ""; ValueData: """{app}\{#AppExe}"" ""%1"""

[Run]
Filename: "{app}\{#AppExe}"; Description: "{cm:LaunchProgram,{#AppName}}"; Flags: nowait postinstall skipifsilent
