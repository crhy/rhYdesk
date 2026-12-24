; rhydesk.iss (task rd29): the rhYdesk Windows installer.
;
; NOT YET RUN: no Windows machine is available in the fleet, so this script has
; never been compiled by Inno Setup or executed. scripts/package-windows.ps1
; builds it when iscc.exe is found and cross-checks the pinned version against
; Cargo.toml; the windows CI job (.github/workflows/windows.yml, also unrun)
; does the same on a runner with Inno Setup installed. Requires Inno Setup 6.3+
; (the x64compatible architecture names); see docs/WINDOWS.md.
;
; What it does:
;   - installs the app to %ProgramFiles%\rhydesk (rhydesk.exe with the bridge
;     rhydesk_ffi.dll beside it) and the programs to %ProgramFiles%\rhydesk\bin
;     (rhydesk.exe CLI, rhydeskd.exe daemon - they cannot share the app's
;     directory because both are named rhydesk.exe)
;   - leaves the sign-in startup registration to the app: on first run the
;     app writes its own Run entry (the startup setting, issue #7), in the
;     logged-in user's session; a service would run in session 0 with no
;     interactive desktop to capture or inject into (docs/WINDOWS.md)
;   - sets the user environment variable RHYDESK_BIN_DIR to the bin
;     directory and broadcasts it (ChangesEnvironment=yes), so programs
;     started from Explorer inherit it without a sign-out; the app does not
;     rely on the variable anyway: it finds the CLI and the daemon in the
;     bin directory beside itself (crates/rhydesk-ffi/src/spawn.rs)
;   - on uninstall: stops the daemon, removes the program files, the Run entry
;     the app wrote, RHYDESK_BIN_DIR, and keeps %LOCALAPPDATA%\rhydesk (the
;     identity vault and machine record) so a reinstall keeps its identity and
;     its grants

#define AppName "rhYdesk"
#define AppVersion "0.1.0"
#define AppPublisher "rhYdesk"
#define AppExeName "rhydesk.exe"

[Setup]
; AppId is stable across versions so upgrades replace, not stack.
AppId={{1e1c95d0-f322-4104-9728-f2fe8a4c8a6b}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisher={#AppPublisher}
DefaultDirName={autopf}\rhydesk
DefaultGroupName={#AppName}
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#AppExeName}
OutputDir=..\..\build\release
OutputBaseFilename=rhydesk-{#AppVersion}-windows-x86_64-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=admin
; The HKCU\Environment write below is broadcast to Explorer, so a program
; started after installing inherits RHYDESK_BIN_DIR without a sign-out and
; sign-in (issue #4: without this the variable never reached the app's
; shell). The app finds the programs beside itself regardless
; (crates/rhydesk-ffi/src/spawn.rs), so this is belt and braces.
ChangesEnvironment=yes
; The payload is produced by scripts/package-windows.ps1 into build\release\stage.

[Files]
; The Flutter app (rhydesk.exe, the bridge rhydesk_ffi.dll beside it, data/).
Source: "..\..\build\release\stage\app\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion
; The CLI and the daemon.
Source: "..\..\build\release\stage\bin\*"; DestDir: "{app}\bin"; Flags: ignoreversion

[Registry]
; How the app finds the CLI and the daemon: RHYDESK_BIN_DIR first, then the
; bin directory beside the app itself, then PATH (crates/rhydesk-ffi/src/
; spawn.rs). The sign-in Run entry is not written here: the app owns that
; setting (issue #7) and registers the interactive user's entry at first run.
Root: HKCU; Subkey: "Environment"; ValueType: string; ValueName: "RHYDESK_BIN_DIR"; ValueData: "{app}\bin"
; The red warning's place (issue #40 step 3): the shipped DB-IP Country Lite
; database beside the app, read offline by the daemon (place.rs GEO_LITE_ENV).
Root: HKCU; Subkey: "Environment"; ValueType: string; ValueName: "RHYDESK_GEOLITE"; ValueData: "{app}\dbip-country-lite.mmdb"

[Run]
; First run creates the identity vault without needing the programs; sharing
; and connecting spawn the CLI, which the app finds in the bin directory
; beside itself and through RHYDESK_BIN_DIR (broadcast by ChangesEnvironment),
; so no sign-out is needed after installing.
; Let other computers reach the host on home and work networks: one inbound
; rule for rhydeskd.exe on the Private and Domain profiles. Public networks stay
; blocked on purpose. Without the rule Windows asked once (or never, for a
; background program) and a phone's connection simply timed out. The old rule
; is deleted first so a reinstall never stacks duplicates.
Filename: "{cmd}"; Parameters: "/C netsh advfirewall firewall delete rule name=""rhYdesk host"" >nul 2>&1 & netsh advfirewall firewall add rule name=""rhYdesk host"" dir=in action=allow program=""{app}\bin\rhydeskd.exe"" enable=yes profile=private,domain"; Flags: runhidden; StatusMsg: "Allowing rhYdesk through Windows Firewall on private networks..."
Filename: "{app}\{#AppExeName}"; Description: "Start {#AppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Stop the daemon before its files are removed; the exit code is ignored when
; the process is not running. (skipifsilent belongs to [Run] only; an uninstall
; always runs its uninstall entries, silent or not.)
Filename: "{cmd}"; Parameters: "/C taskkill /im rhydeskd.exe >nul 2>&1 || exit /b 0"; Flags: runhidden; RunOnceId: "StopDaemon"
; Remove the firewall rule the installer added.
Filename: "{cmd}"; Parameters: "/C netsh advfirewall firewall delete rule name=""rhYdesk host"" >nul 2>&1 || exit /b 0"; Flags: runhidden; RunOnceId: "DeleteFirewallRule"

[Code]
// The Run entry is written by the app itself at first run (the sign-in
// startup setting, issue #7), so the installer did not create it and would
// not remove it on uninstall: delete it here. The value name matches
// WINDOWS_RUN_VALUE in crates/rhydesk-ffi/src/startup.rs.
procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  ResultCode: Integer;
begin
  if CurUninstallStep = usUninstall then
    Exec(ExpandConstant('{cmd}'),
      '/C reg delete HKCU\Software\Microsoft\Windows\CurrentVersion\Run /v rhYdesk /f >nul 2>&1 || exit /b 0',
      '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;

// %LOCALAPPDATA%\rhydesk is never touched: the vault and the machine record
// survive uninstall, so a reinstall keeps its identity and its grants.