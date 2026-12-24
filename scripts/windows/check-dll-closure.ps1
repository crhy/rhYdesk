# check-dll-closure.ps1 (task rd46c): prove the rhYdesk Windows bundle's DLL
# closure - the regression check for "CI could not see it".
#
# WHY: every MSVC-built binary in the bundle (the Flutter runner rhydesk.exe,
# the CLI, the daemon rhydeskd.exe and the bridge rhydesk_ffi.dll) imports the
# VC++ runtime - VCRUNTIME140.dll, VCRUNTIME140_1.dll, MSVCP140.dll. GitHub's
# hosted runners have that runtime installed system-wide, so CI never saw the
# missing DLLs; on a clean PC the bundle died with "VCRUNTIME140.dll was not
# found" (issue #4, rhY's test-2026-12-18 build). The packaging now ships the
# three app-local (scripts/package-windows.ps1); this check proves the bundle
# needs nothing else: on the extracted zip AND on a silent install of the
# setup.exe, every .exe/.dll in the bundle is listed with dumpbin
# /dependents, and every import must either ship in the bundle itself or be an
# OS DLL on the explicit allowlist below. The VC++ runtime files are never on
# the allowlist - that is the whole point - and the script asserts it.
#
# Fails loudly, listing the missing DLL and the importer. Evidence of the
# pre-fix failure and of the green run: build/rd46c/ (issue #4).

[CmdletBinding()]
param(
    [string]$ReleaseDir
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
if (-not $ReleaseDir) { $ReleaseDir = Join-Path $repoRoot "build\release" }
if (-not (Test-Path $ReleaseDir)) { throw "no release directory at $ReleaseDir; run the packaging step first" }

$zip = Get-ChildItem -Path $ReleaseDir -Filter "rhydesk-*-windows-x86_64.zip" | Select-Object -First 1
if (-not $zip) { throw "no rhydesk-*-windows-x86_64.zip under $ReleaseDir" }
$setup = Get-ChildItem -Path $ReleaseDir -Filter "rhydesk-*-windows-x86_64-setup.exe" | Select-Object -First 1
if (-not $setup) { throw "no rhydesk-*-windows-x86_64-setup.exe under $ReleaseDir; the bundle job installs Inno Setup" }

# dumpbin comes with the MSVC toolchain; find it through vswhere, the same way
# the packaging finds the VC++ redist (task rd46c).
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) { throw "vswhere not found at $vswhere; the closure check needs the MSVC toolchain's dumpbin" }
$vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1
if (-not $vsPath) { throw "vswhere found no Visual Studio installation with the MSVC C++ tools" }
$dumpbin = Get-ChildItem -Path (Join-Path $vsPath "VC\Tools\MSVC") -Directory |
    ForEach-Object { Join-Path $_.FullName "bin\Hostx64\x64\dumpbin.exe" } |
    Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $dumpbin) { throw "no dumpbin.exe under $vsPath\VC\Tools\MSVC" }
Write-Host "dumpbin: $dumpbin"

# The explicit OS allowlist (task rd46c): the DLLs the bundle may rely on
# Windows for. Everything here ships with Windows 10+; the api-ms-win-* /
# ext-ms-win-* API sets (the UCRT's) are the only wildcards. VCRUNTIME* and
# MSVCP* are NOT here - they are not part of Windows and must ship app-local
# (asserted below). The second block was added from the measured imports of
# the pre-fix bundle (run 50404856312, build/rd46c/repro-run.txt): the
# Flutter engine imports psapi/rpcrt4/imm32/opengl32/uiautomationcore/
# oleacc/propsys, the Rust binaries bcryptprimitives (getrandom's
# BCryptGenRandom path) and the Inno uninstaller imports mpr - every one of
# them ships with Windows, none is the VC++ runtime.
$osDlls = @(
    "kernel32.dll", "kernelbase.dll", "user32.dll", "gdi32.dll", "advapi32.dll",
    "shell32.dll", "shlwapi.dll", "ole32.dll", "oleaut32.dll", "comctl32.dll",
    "comdlg32.dll", "d3d11.dll", "dxgi.dll", "dwmapi.dll", "dcomp.dll",
    "dinput8.dll", "xinput1_4.dll", "xinput9_1_0.dll", "uxtheme.dll",
    "shcore.dll", "setupapi.dll", "winmm.dll", "version.dll", "ws2_32.dll",
    "mswsock.dll", "iphlpapi.dll", "bcrypt.dll", "crypt32.dll", "secur32.dll",
    "userenv.dll", "ntdll.dll", "ucrtbase.dll",
    "psapi.dll", "rpcrt4.dll", "imm32.dll", "opengl32.dll",
    "uiautomationcore.dll", "oleacc.dll", "propsys.dll",
    "bcryptprimitives.dll", "mpr.dll",
    # msvcrt.dll: the legacy CRT every Windows ships; the mingw-built
    # tailscale.dll (the embedded mesh client, task rk3m) imports it.
    "msvcrt.dll"
)
foreach ($forbidden in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll")) {
    if ($osDlls -contains $forbidden) {
        throw "$forbidden must never be on the OS allowlist: it is not part of Windows and ships app-local"
    }
}

function Get-ImportedDlls([string]$path) {
    $out = & $dumpbin /dependents $path
    if ($LASTEXITCODE -ne 0) { throw "dumpbin /dependents failed (exit $LASTEXITCODE) for $path" }
    $deps = New-Object System.Collections.Generic.List[string]
    $inList = $false
    foreach ($line in $out) {
        $t = "$line".Trim()
        if ($t.StartsWith("Image has the following dependencies")) { $inList = $true; continue }
        if (-not $inList) { continue }
        if ($t -eq "") { continue }
        if ($t -match "^.+\.dll$") { $deps.Add($t); continue }
        break
    }
    return $deps
}

function Test-BundleClosure([string]$label, [string]$root) {
    Write-Host "== DLL closure: $label ($root) =="
    $bundleDlls = @{}
    Get-ChildItem -Path $root -Recurse -File -Filter *.dll | ForEach-Object { $bundleDlls[$_.Name.ToLowerInvariant()] = $true }
    $bins = Get-ChildItem -Path $root -Recurse -File |
        Where-Object { $_.Extension -eq ".exe" -or $_.Extension -eq ".dll" } |
        Sort-Object FullName
    $missing = New-Object System.Collections.Generic.List[object]
    foreach ($bin in $bins) {
        $rel = $bin.FullName.Substring($root.Length).TrimStart("\")
        $deps = Get-ImportedDlls $bin.FullName
        Write-Host ("  {0}: {1}" -f $rel, ($deps -join ", "))
        foreach ($dep in $deps) {
            $dl = $dep.ToLowerInvariant()
            if ($bundleDlls.ContainsKey($dl)) { continue }
            if ($osDlls -contains $dl) { continue }
            if ($dl.StartsWith("api-ms-win-") -or $dl.StartsWith("ext-ms-win-")) { continue }
            $missing.Add([pscustomobject]@{ Dll = $dep; Importer = $bin.FullName })
        }
    }
    return $missing
}

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("rhydesk-closure-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $zipTree = Join-Path $tmp "zip"
    Expand-Archive -Path $zip.FullName -DestinationPath $zipTree -Force

    $installDir = Join-Path $tmp "installed"
    New-Item -ItemType Directory -Path $installDir | Out-Null
    Write-Host "== silent install: $($setup.Name) -> $installDir =="
    $proc = Start-Process -FilePath $setup.FullName -ArgumentList @("/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/DIR=$installDir") -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "the silent install exited with code $($proc.ExitCode)" }

    # The installer's firewall rule: inbound for the installed rhydeskd.exe on
    # the Private and Domain profiles only (a phone timed out without it).
    $rule = Get-NetFirewallRule -DisplayName "rhYdesk host" -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $rule) { throw "the installer added no 'rhYdesk host' firewall rule" }
    $program = ($rule | Get-NetFirewallApplicationFilter).Program
    $expected = Join-Path $installDir "bin\rhydeskd.exe"
    if ($program -ne $expected) { throw "the firewall rule allows '$program', expected '$expected'" }
    if ($rule.Direction -ne "Inbound" -or $rule.Action -ne "Allow") { throw "the firewall rule is not an inbound allow" }
    $profiles = "$($rule.Profile)"
    if ($profiles -match "Public" -or $profiles -eq "Any") { throw "the firewall rule opens public networks ($profiles)" }
    if ($profiles -notmatch "Private") { throw "the firewall rule does not cover private networks ($profiles)" }
    Write-Host "firewall rule OK: inbound allow for $program on $profiles"

    $missing = New-Object System.Collections.Generic.List[object]
    foreach ($tree in @(
        [pscustomobject]@{ Label = "extracted zip ($($zip.Name))"; Root = $zipTree },
        [pscustomobject]@{ Label = "silent install ($($setup.Name))"; Root = $installDir }
    )) {
        foreach ($m in @(Test-BundleClosure $tree.Label $tree.Root)) { $missing.Add($m) }
    }

    if ($missing.Count -gt 0) {
        Write-Host ""
        Write-Host "DLL CLOSURE FAILED - the bundle imports DLLs that are neither in the bundle nor OS DLLs:"
        foreach ($m in $missing) {
            Write-Host ("  MISSING: {0}  (imported by {1})" -f $m.Dll, $m.Importer)
        }
        exit 1
    }

    # The embedded mesh client must really be inside (task rk3m, step 6): the
    # installer carries tailscale.dll beside the app and the daemon, and the
    # two binaries that use it import it by name.
    foreach ($tree in @(
        # The zip keeps the app in app\; the installer puts it beside bin\.
        [pscustomobject]@{ Label = "zip"; Root = $zipTree; App = "app\" },
        [pscustomobject]@{ Label = "install"; Root = $installDir; App = "" }
    )) {
        foreach ($rel in @("$($tree.App)tailscale.dll", "bin\tailscale.dll")) {
            $p = Join-Path $tree.Root $rel
            if (-not (Test-Path $p)) { throw "the $($tree.Label) tree has no $rel - the mesh client is not inside" }
        }
        foreach ($importer in @("bin\rhydeskd.exe", "$($tree.App)rhydesk_ffi.dll")) {
            $deps = Get-ImportedDlls (Join-Path $tree.Root $importer)
            if ($deps -notcontains "tailscale.dll") {
                throw "$importer in the $($tree.Label) tree does not import tailscale.dll - the embedded mesh client is not wired in"
            }
        }
    }
    Write-Host "mesh client OK: tailscale.dll ships beside the app and the daemon, and both import it"

    Write-Host ""
    Write-Host "DLL closure OK: every import of every exe/dll in both trees ships in the bundle or is an OS DLL"
} finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}