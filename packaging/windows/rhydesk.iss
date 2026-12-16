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
;   - starts the daemon at logon from the user's Run entry, in the logged-in
;     user's session: a service would run in session 0 with no interactive
;     desktop to capture or inject into (docs/WINDOWS.md)
;   - sets the user environment variable RHYDESK_BIN_DIR to the bin directory,
;     which is how the app finds the CLI and the daemon (crates/rhydesk-ffi/src/
;     spawn.rs). Environment changes reach processes only after the shell
;     refreshes, so sign out and back in once after installing
;   - on uninstall: stops the daemon, removes the program files, the Run entry
;     and RHYDESK_BIN_DIR, and keeps %LOCALAPPDATA%\rhydesk (the identity vault
;     and machine record) so a reinstall keeps its identity and its grants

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
; The payload is produced by scripts/package-windows.ps1 into build\release\stage.

[Files]
; The Flutter app (rhydesk.exe, the bridge rhydesk_ffi.dll beside it, data/).
Source: "..\..\build\release\stage\app\*"; DestDir: "{app}"; Flags: recursesubdirs createallsubdirs ignoreversion
; The CLI and the daemon.
Source: "..\..\build\release\stage\bin\*"; DestDir: "{app}\bin"; Flags: ignoreversion

[Registry]
; Start the host daemon at logon, in the user's session (not a service).
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "rhYdesk"; ValueData: """{app}\bin\rhydeskd.exe"""
; How the app finds the CLI and the daemon (RHYDESK_BIN_DIR, then PATH).
Root: HKCU; Subkey: "Environment"; ValueType: string; ValueName: "RHYDESK_BIN_DIR"; ValueData: "{app}\bin"

[Run]
; First run creates the identity vault without needing the programs; sharing
; and connecting spawn the CLI, which needs RHYDESK_BIN_DIR to have reached the
; shell (sign out and back in once after installing).
Filename: "{app}\{#AppExeName}"; Description: "Start {#AppName}"; Flags: nowait postinstall skipifsilent

[UninstallRun]
; Stop the daemon before its files are removed; the exit code is ignored when
; the process is not running.
; skipifsilent is a [Run]-only flag (iscc refuses it here), and a silent
; uninstall must stop the daemon too.
Filename: "{cmd}"; Parameters: "/C taskkill /im rhydeskd.exe >nul 2>&1 || exit /b 0"; Flags: runhidden; RunOnceId: "StopDaemon"

; %LOCALAPPDATA%\rhydesk is never touched: the vault and the machine record
; survive uninstall, so a reinstall keeps its identity and its grants.