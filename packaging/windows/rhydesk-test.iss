; rhydesk-test.iss (task rk4): the Windows installer for the test build.
; Same payload as packaging\windows\rhydesk.iss, compiled with Inno Setup 6.0.5
; (the fleet has no Windows machine; iscc runs under wine). The Flutter GUI
; bundle could not be built here (no MSVC), so the app slot carries the CLI
; binary; docs\INSTALL-TEST-BUILD.md records this.

#define AppName "rhYdesk"
#define AppVersion "0.1.0"
#define AppPublisher "rhYdesk"
#define AppExeName "rhydesk.exe"

[Setup]
AppId={{1e1c95d0-f322-4104-9728-f2fe8a4c8a6b}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\rhydesk
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExeName}
OutputDir=..\..\build\rk4
OutputBaseFilename=rhydesk-{#AppVersion}-windows-x86_64-setup
Compression=lzma
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
PrivilegesRequired=admin
ChangesEnvironment=yes

[Files]
Source: "..\..\build\rk4\stage\app\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion
Source: "..\..\build\rk4\stage\bin\*"; DestDir: "{app}\bin"; Flags: ignoreversion

[Registry]
Root: HKCU; Subkey: "Environment"; ValueType: string; ValueName: "RHYDESK_BIN_DIR"; ValueData: "{app}\bin"

[Run]
Filename: "{cmd}"; Parameters: "/C netsh advfirewall firewall delete rule name=""rhYdesk host"" >nul 2>&1 & netsh advfirewall firewall add rule name=""rhYdesk host"" dir=in action=allow program=""{app}\bin\rhydeskd.exe"" enable=yes profile=private,domain"; Flags: runhidden; StatusMsg: "Allowing rhYdesk through Windows Firewall on private networks..."
Filename: "{app}\{#AppExeName}"; Description: "Start {#AppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
Filename: "{cmd}"; Parameters: "/C taskkill /im rhydeskd.exe >nul 2>&1 || exit /b 0"; Flags: runhidden; RunOnceId: "StopDaemon"
Filename: "{cmd}"; Parameters: "/C netsh advfirewall firewall delete rule name=""rhYdesk host"" >nul 2>&1 || exit /b 0"; Flags: runhidden; RunOnceId: "DeleteFirewallRule"

[Code]
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
    Exec(ExpandConstant('{cmd}'),
      '/C reg delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v rhYdesk /f >nul 2>&1 || exit /b 0',
      '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;