# package-windows.ps1 (task rd29): build the rhYdesk Windows release artefacts.
#
# RAN green on the ci/rd30b-windows-link-and-lints branch (GitHub run
# 49702941006: zip + installer + SHA256SUMS); the pinned-libvpx form of the
# workflow (.github/workflows/windows.yml, task rd32) takes its first run on
# the push of the branch carrying it. See docs/WINDOWS.md.
#
# Produces, in build\release\ (ignored by git):
#   rhydesk-<version>-windows-x86_64.zip          the payload tree plus an
#                                                 INSTALL note
#   rhydesk-<version>-windows-x86_64-setup.exe    the Inno Setup installer
#                                                 (packaging\windows\rhydesk.iss),
#                                                 built only when iscc.exe is
#                                                 found; skipped with a note
#                                                 otherwise
#   SHA256SUMS                                    one line per artefact
#
# Payload layout (what the installer reproduces):
#   rhydesk.exe            the Flutter app (with rhydesk_ffi.dll beside it,
#                          which the FRB loader opens by name)
#   bin\rhydesk.exe        the CLI
#   bin\rhydeskd.exe       the host daemon
#   tailscale.dll          the embedded mesh client (task rk3m), app-local
#                          beside the app and the daemon: the mesh node runs
#                          in the daemon's process, user space, no driver
#   VCRUNTIME140.dll,      the VC++ runtime, app-local next to every exe
#   VCRUNTIME140_1.dll,    (issue #4: the MSVC-built binaries import them
#   MSVCP140.dll           and a clean PC has none of them; the CI runner
#                          does, which is why only rhY's PC saw it)
# The CLI and the app cannot share one directory: both are named rhydesk.exe,
# so the programs live under bin\ and the app finds them through
# RHYDESK_BIN_DIR (which the installer sets) or PATH.
#
# Inputs: cargo (the rhydesk and rhydeskd release binaries and the
# rhydesk_ffi.dll cdylib) and flutter (the Windows bundle). libvpx comes from
# vcpkg, and the workflow points the session crate's build script at it with
# RHYDESK_VPX_DIR (docs/WINDOWS.md "Building"). Build output stays in target\
# and app\build (ignored).
[CmdletBinding()]
param(
    [string]$Flutter
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $repoRoot

if (-not $Flutter -and $env:FLUTTER) { $Flutter = $env:FLUTTER }
if (-not $Flutter) {
    $found = Get-Command flutter -ErrorAction SilentlyContinue
    if ($found) { $Flutter = $found.Source }
    elseif (Test-Path "$HOME\flutter\bin\flutter.bat") { $Flutter = "$HOME\flutter\bin\flutter.bat" }
    else { throw "flutter not found; pass -Flutter or set the FLUTTER environment variable" }
}

$versionLine = Select-String -Path Cargo.toml -Pattern '^version = "([^"]+)"' | Select-Object -First 1
if (-not $versionLine) { throw "no workspace version in Cargo.toml" }
$version = $versionLine.Matches[0].Groups[1].Value

# The app shows its own version and the commit it was built from (task rk4),
# the same defines package-linux.sh passes: the pubspec version for the app,
# the short commit for both (the daemon embeds it through its build.rs).
$appVersionLine = Select-String -Path app\pubspec.yaml -Pattern '^version: (\S+)' | Select-Object -First 1
if (-not $appVersionLine) { throw "no version in app\pubspec.yaml" }
$appVersion = $appVersionLine.Matches[0].Groups[1].Value
$commit = "unknown"
try {
    $commitOut = git rev-parse --short HEAD
    if ($LASTEXITCODE -eq 0 -and $commitOut) { $commit = $commitOut.Trim() }
} catch { }

$out = Join-Path $repoRoot "build\release"
$stage = Join-Path $out "stage"
Remove-Item -Recurse -Force $out -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $out | Out-Null

Write-Host "== building the Rust release binaries =="
# The embedded mesh client (task rk3m): the daemon and the bridge link
# tailscale.dll (its import library comes from the pinned-source build,
# scripts/build-tsnet.sh --only x86_64-windows; the workflow stages it into
# build\tsnet\x86_64-windows before this runs). The DLL itself ships app-local
# below, next to every exe that loads it.
$tsnetDir = Join-Path $repoRoot "build\tsnet\x86_64-windows"
$tsnetDll = Join-Path $tsnetDir "tailscale.dll"
if (-not (Test-Path $tsnetDll)) {
    throw "build\tsnet\x86_64-windows\tailscale.dll missing; run scripts/build-tsnet.sh --only x86_64-windows first (the workflow stages it here)"
}
cargo build --release --bin rhydesk --bin rhydeskd
cargo build --release -p rhydesk-ffi
foreach ($f in @("target\release\rhydesk.exe", "target\release\rhydeskd.exe", "target\release\rhydesk_ffi.dll")) {
    if (-not (Test-Path $f)) { throw "$f missing after cargo build" }
}

Write-Host "== building the Flutter Windows bundle =="
Push-Location "app"
try {
    & $Flutter build windows "--dart-define=RHYDESK_VERSION=$appVersion" "--dart-define=RHYDESK_COMMIT=$commit"
} finally {
    Pop-Location
}
$bundle = "app\build\windows\x64\runner\Release"
$bundleExe = Join-Path $bundle "rhydesk.exe"
if (-not (Test-Path $bundleExe)) { throw "$bundleExe missing after flutter build" }
# The bridge sits beside the executable: the FRB loader opens rhydesk_ffi.dll by
# name, and the Windows loader searches the executable's own directory first.
Copy-Item "target\release\rhydesk_ffi.dll" $bundle -Force

Write-Host "== assembling the payload =="
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path (Join-Path $stage "bin") | Out-Null
Copy-Item "target\release\rhydesk.exe" (Join-Path $stage "bin\rhydesk.exe")
Copy-Item "target\release\rhydeskd.exe" (Join-Path $stage "bin\rhydeskd.exe")
New-Item -ItemType Directory -Force -Path (Join-Path $stage "app") | Out-Null
Copy-Item (Join-Path $bundle "*") (Join-Path $stage "app") -Recurse -Force

# The embedded mesh client ships app-local (task rk3m): rhydeskd.exe in bin\
# and the bridge rhydesk_ffi.dll in app\ load tailscale.dll from their own
# directory, so both carry it. No Tailscale install, no driver, no admin rights
# at run time: the node runs in the daemon's own process (tsnet, user space).
Copy-Item $tsnetDll (Join-Path $stage "app") -Force
Copy-Item $tsnetDll (Join-Path $stage "bin") -Force
Write-Host "  tailscale.dll -> app\ and bin\ (embedded mesh client)"

# The red warning's place (issue #40 step 3): the pinned DB-IP Country Lite
# database, fetched and sha256-verified here at build time and shipped
# app-local. The daemon reads it offline and never asks a website; the
# installer points RHYDESK_GEOLITE at it (packaging/windows/rhydesk.iss).
$pin = Get-Content "crates\rhydesk-daemon\geolite.pin"
$geoUrl = ($pin | Where-Object { $_ -like 'url = *' }) -replace '^url = ', ''
$geoSha = ($pin | Where-Object { $_ -like 'sha256 = *' }) -replace '^sha256 = ', ''
if (-not $geoUrl -or -not $geoSha) { throw "crates\rhydesk-daemon\geolite.pin is incomplete" }
$geoGz = Join-Path $stage "app\dbip-country-lite.mmdb.gz"
# Our own release first (db-ip.com drops its monthly files), the pinned
# db-ip.com URL second; both must have the pinned sha256.
$inputsUrl = "https://github.com/crhy/rhYdesk/releases/download/build-inputs/dbip-country-lite.mmdb.gz"
$geoOk = $false
foreach ($candidate in @($inputsUrl, $geoUrl)) {
    Write-Host "  fetching $candidate"
    try { Invoke-WebRequest -Uri $candidate -OutFile $geoGz -UseBasicParsing } catch { continue }
    $geoActual = (Get-FileHash $geoGz -Algorithm SHA256).Hash.ToLower()
    if ($geoActual -eq $geoSha) { $geoOk = $true; break }
    Write-Host "  sha256 mismatch from $candidate, trying the next source"
}
if (-not $geoOk) { throw "neither the build-inputs release nor db-ip.com gave the pinned database" }
$geoMmdb = Join-Path $stage "app\dbip-country-lite.mmdb"
# .NET resolves relative paths against the process, not PowerShell's location.
$inFs = [IO.File]::OpenRead((Resolve-Path $geoGz).ProviderPath)
$gunzip = New-Object IO.Compression.GzipStream($inFs, [IO.Compression.CompressionMode]::Decompress)
$outFs = [IO.File]::Create((Join-Path (Resolve-Path (Split-Path $geoMmdb)).ProviderPath (Split-Path $geoMmdb -Leaf)))
try { $gunzip.CopyTo($outFs) } finally { $outFs.Close(); $gunzip.Close(); $inFs.Close() }
if ((Get-Item $geoMmdb).Length -lt 1MB) { throw "the unpacked place database is too small" }
Remove-Item $geoGz -Force
Write-Host "  dbip-country-lite.mmdb -> app\ (the warning's place, CC BY 4.0)"

# The VC++ runtime ships app-local (issue #4, task rd46c). The MSVC-built
# binaries in this bundle - the Flutter runner rhydesk.exe, the CLI, the
# daemon and the rhydesk_ffi.dll bridge - import VCRUNTIME140.dll,
# VCRUNTIME140_1.dll and MSVCP140.dll. GitHub's hosted runners have the
# runtime system-wide, so CI never saw the problem; rhY's clean PC died with
# "VCRUNTIME140.dll was not found" on the 2026-12-18 test build. Flutter's
# documented deployment for this is app-local: copy the three DLLs from the
# build machine's Visual Studio redist next to the exes. The staging tree is
# what both the ZIP and the installer are built from, so both carry them;
# scripts/windows/check-dll-closure.ps1 proves the closure in CI.
Write-Host "== shipping the VC++ runtime app-local (issue #4) =="
$redistRoot = $null
if ($env:VCToolsRedistDir) { $redistRoot = $env:VCToolsRedistDir }
else {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $vsPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1
        if ($vsPath) { $redistRoot = Join-Path $vsPath "VC\Redist\MSVC" }
    }
}
if (-not $redistRoot -or -not (Test-Path $redistRoot)) {
    throw "VC++ redist directory not found (VCToolsRedistDir unset and vswhere found no VC\Redist\MSVC); the bundle ships VCRUNTIME140.dll app-local and needs the redist"
}
$crt = $null
if ($env:VCToolsRedistDir) {
    $crt = Get-ChildItem -Path (Join-Path $redistRoot "x64") -Directory -Filter "Microsoft.VC14*.CRT" -ErrorAction SilentlyContinue | Sort-Object Name -Descending | Select-Object -First 1
}
if (-not $crt) {
    # Newest MSVC redist version first; the per-DLL check below fails loudly
    # if one of the three is missing from the directory it picks.
    $crt = Get-ChildItem -Path $redistRoot -Directory -ErrorAction SilentlyContinue | Sort-Object Name -Descending |
        ForEach-Object { Get-ChildItem -Path (Join-Path $_.FullName "x64") -Directory -Filter "Microsoft.VC14*.CRT" -ErrorAction SilentlyContinue } |
        Select-Object -First 1
}
if (-not $crt) { throw "no Microsoft.VC14*.CRT directory under $redistRoot; the bundle ships the VC++ runtime app-local and needs it" }
foreach ($dll in @("VCRUNTIME140.dll", "VCRUNTIME140_1.dll", "MSVCP140.dll")) {
    $src = Join-Path $crt.FullName $dll
    if (-not (Test-Path $src)) { throw "$src missing in the VS redist ($($crt.FullName)); the bundle ships it app-local (issue #4)" }
    Copy-Item $src (Join-Path $stage "app") -Force
    Copy-Item $src (Join-Path $stage "bin") -Force
    Write-Host "  $dll -> app\ and bin\"
}

$install = @'
rhYdesk WINDOWS_VERSION - Windows x86_64

This ZIP is exactly what the installer reproduces.

Layout:
  rhydesk.exe        the app (the bridge rhydesk_ffi.dll sits beside it)
  bin\rhydesk.exe    the CLI
  bin\rhydeskd.exe   the host daemon
  tailscale.dll      the embedded mesh client, beside the app and the daemon

The VC++ runtime (VCRUNTIME140.dll, VCRUNTIME140_1.dll, MSVCP140.dll)
ships app-local next to the programs (issue #4), so the bundle runs on
a clean PC with no Visual Studio runtime installed.

The mesh client is built in (task rk3m): the daemon's mesh node runs in
its own process - no Tailscale install, no driver, no admin rights. To
join a mesh, give the machine the owner's single-use invite:

    bin\rhydesk.exe mesh join <server-url> <key>

The daemon then answers mesh members beside the LAN; with no invite it
works on the local network alone. Joining a new machine still needs the
owner's approval, as always.

Run the app, then either use it or the CLI. The app finds the CLI and the
daemon through RHYDESK_BIN_DIR or PATH; unpacked, point it at the bin folder:

    $env:RHYDESK_BIN_DIR = "<this folder>\bin"
    .\app\rhydesk.exe

The installer (rhydesk-WINDOWS_VERSION-windows-x86_64-setup.exe) puts the
programs under %ProgramFiles%\rhydesk, starts the daemon at logon from the
user's Run entry, sets RHYDESK_BIN_DIR to the bin directory, and on uninstall
keeps %LOCALAPPDATA%\rhydesk so a reinstall keeps its identity. Sign out and
back in once after installing so the logon entry and the environment variable
take effect.

Live desktop use is not yet verified on a Windows machine (docs\WINDOWS.md).
'@
$install = $install.Replace("WINDOWS_VERSION", $version)
Set-Content -Path (Join-Path $out "INSTALL") -Value $install -Encoding UTF8

$zip = Join-Path $out "rhydesk-$version-windows-x86_64.zip"
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip -CompressionLevel Optimal

Write-Host "== building the installer =="
$issPath = "packaging\windows\rhydesk.iss"
$issVersionLine = Select-String -Path $issPath -Pattern '^#define AppVersion "([^"]+)"' | Select-Object -First 1
if (-not $issVersionLine) { throw "no AppVersion define in $issPath" }
$issVersion = $issVersionLine.Matches[0].Groups[1].Value
if ($issVersion -ne $version) {
    throw "$issPath pins AppVersion $issVersion but Cargo.toml says $version; keep them in sync"
}
$isccPath = $null
$isccCmd = Get-Command iscc.exe -ErrorAction SilentlyContinue
if ($isccCmd) {
    $isccPath = $isccCmd.Source
} else {
    foreach ($candidate in @(
        (Join-Path ${env:ProgramFiles} "Inno Setup 6\iscc.exe"),
        (Join-Path ${env:ProgramFiles(x86)} "Inno Setup 6\iscc.exe")
    )) {
        if (Test-Path $candidate) { $isccPath = $candidate; break }
    }
}
$artefacts = @($zip)
if ($isccPath) {
    & $isccPath $issPath
    if ($LASTEXITCODE -ne 0) { throw "iscc failed with exit code $LASTEXITCODE" }
    $artefacts += (Join-Path $out "rhydesk-$version-windows-x86_64-setup.exe")
} else {
    Write-Host "note: iscc.exe not found; the installer was skipped (the ZIP carries the same payload)"
}

Write-Host "== writing SHA256SUMS =="
$lines = foreach ($a in $artefacts) {
    $hash = (Get-FileHash -Algorithm SHA256 -Path $a).Hash.ToLower()
    "{0}  {1}" -f $hash, (Split-Path -Leaf $a)
}
# BOM-less UTF-8 with LF newlines: Windows PowerShell's Set-Content/Out-File
# -Encoding UTF8 writes a UTF-8 BOM and CRLF, and `sha256sum -c` on Linux
# rejects the BOM-prefixed first line. Encoding.UTF8.GetBytes emits the bytes
# without the BOM preamble, so WriteAllBytes writes exactly what Linux
# coreutils expects; the bundle job then verifies the file with `sha256sum -c`
# under bash (task rd46b).
$sums = ($lines -join "`n") + "`n"
[System.IO.File]::WriteAllBytes((Join-Path $out "SHA256SUMS"), [System.Text.Encoding]::UTF8.GetBytes($sums))

Remove-Item -Recurse -Force $stage
Write-Host "done: $out"
Get-ChildItem $out | Format-Table Name, Length