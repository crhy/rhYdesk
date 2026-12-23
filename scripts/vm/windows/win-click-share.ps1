# win-click-share.ps1 - drive the rhYdesk app on the guest's console desktop
# for the gate: create the identity when first run is still needed, then open
# the share window so its QR shows up in the gate's QMP screendumps. Started
# as a scheduled task - the only supported way for a script to act on the
# interactive console desktop while the gate drives the box over SSH (a
# process started over SSH lands in the sshd session, session 0, and sees no
# desktop window there).
#
# Flutter exposes no UIA controls (a UIA client sees a single Pane), so the
# app is driven with synthesized clicks at the build's deterministic layout:
# the window origin is fixed at (10,10) (app/windows/runner/main.cpp) and the
# card/strip geometry is fixed for the gated build. The page is told apart by
# pixels: the first-run card carries the solid primary-colour "Create
# identity" button in a fixed rect, the main view carries none there. Every
# click point below was measured against the gated artifact's own captures.
#
# Usage: win-click-share.ps1 -Log <path> [-DisplayName <name>]
param(
    [Parameter(Mandatory = $true)][string]$Log,
    [string]$DisplayName = 'Gate host'
)

$ErrorActionPreference = 'Stop'
function Say([string]$message) {
    Add-Content -Path $Log -Value ("{0} {1}" -f (Get-Date -Format 'HH:mm:ss.fff'), $message)
}

try {
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -AssemblyName System.Drawing
    $src = @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class ClickWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr l);
    [DllImport("user32.dll")] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, IntPtr extra);
    [DllImport("user32.dll")] public static extern IntPtr PrintWindow(IntPtr h, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern IntPtr GetDC(IntPtr h);
    [DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleDC(IntPtr hdc);
    [DllImport("gdi32.dll")] public static extern IntPtr CreateCompatibleBitmap(IntPtr hdc, int w, int h);
    [DllImport("gdi32.dll")] public static extern bool SelectObject(IntPtr hdc, IntPtr h);
    [DllImport("gdi32.dll")] public static extern bool DeleteDC(IntPtr hdc);
    [DllImport("gdi32.dll")] public static extern bool DeleteObject(IntPtr h);
    [DllImport("user32.dll")] public static extern bool ReleaseDC(IntPtr h, IntPtr hdc);
}
"@
    Add-Type -TypeDefinition $src

    # The app window appears with its first frame; EnumWindows finds it (the
    # process's MainWindowHandle stays 0 for the Flutter window).
    $script:appHwnd = [IntPtr]::Zero
    $deadline = (Get-Date).AddSeconds(30)
    while ((Get-Date) -lt $deadline -and $script:appHwnd -eq [IntPtr]::Zero) {
        $cb = [ClickWin+EnumProc]{
            param($h, $l)
            $cls = New-Object System.Text.StringBuilder 256
            [void][ClickWin]::GetClassName($h, $cls, 256)
            if ($cls.ToString() -eq 'FLUTTER_RUNNER_WIN32_WINDOW' -and
                [ClickWin]::IsWindowVisible($h)) {
                $script:appHwnd = $h
                return $false
            }
            return $true
        }
        [void][ClickWin]::EnumWindows($cb, [IntPtr]::Zero)
        if ($script:appHwnd -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 300 }
    }
    if ($script:appHwnd -eq [IntPtr]::Zero) { Say 'FAIL no app window'; exit 1 }
    $hwnd = $script:appHwnd
    Say ("WINDOW hwnd=" + $hwnd)

    # The probe's own console window would sit on top of the app in the
    # gate's screendumps; minimise every console before touching the UI.
    $cb = [ClickWin+EnumProc]{
        param($h, $l)
        $cls = New-Object System.Text.StringBuilder 256
        [void][ClickWin]::GetClassName($h, $cls, 256)
        if (($cls.ToString() -eq 'CASCADIA_HOSTING_WINDOW_CLASS' -or
             $cls.ToString() -eq 'ConsoleWindowClass') -and
            -not [ClickWin]::IsIconic($h)) {
            [void][ClickWin]::ShowWindow($h, 6)
        }
        return $true
    }
    [void][ClickWin]::EnumWindows($cb, [IntPtr]::Zero)

    function Snap-Bitmap {
        $hdcScreen = [ClickWin]::GetDC([IntPtr]::Zero)
        $hdc = [ClickWin]::CreateCompatibleDC($hdcScreen)
        $hbmp = [ClickWin]::CreateCompatibleBitmap($hdcScreen, 1100, 780)
        $null = [ClickWin]::SelectObject($hdc, $hbmp)
        $null = [ClickWin]::PrintWindow($hwnd, $hdc, 2)
        $bmp = [System.Drawing.Bitmap]::FromHbitmap($hbmp)
        $null = [ClickWin]::DeleteObject($hbmp)
        $null = [ClickWin]::DeleteDC($hdc)
        $null = [ClickWin]::ReleaseDC([IntPtr]::Zero, $hdcScreen)
        return $bmp
    }

    # Wait for the first frame: an unpainted Flutter window is a flat colour,
    # a painted page carries the card, text and button edges. The cap is
    # generous because a freshly installed app under load can take a while to
    # put its first frame up; if the window is still flat after it, say so
    # loudly - a flat window reads as "no first-run button" and must never be
    # mistaken for the main view.
    $deadline = (Get-Date).AddSeconds(45)
    $seenCount = 0
    while ((Get-Date) -lt $deadline) {
        $bmp = Snap-Bitmap
        $seen = @{}
        for ($y = 0; $y -lt 720; $y += 24) {
            for ($x = 0; $x -lt 1044; $x += 24) {
                $c = $bmp.GetPixel($x, $y)
                $seen["$($c.R),$($c.G),$($c.B)"] = 1
            }
        }
        $bmp.Dispose()
        $seenCount = $seen.Count
        if ($seenCount -gt 10) { break }
        Start-Sleep -Milliseconds 400
    }
    if ($seenCount -le 10) { Say 'FAIL window never painted'; exit 1 }

    # Count primary-colour pixels (#126caa) in the rect where the first-run
    # card's "Create identity" button sits (capture coords; the window is at
    # screen (10,10), so capture = screen - 10). First run: ~880 of 1825
    # samples; the main view: 0.
    function Test-FirstRun {
        $bmp = Snap-Bitmap
        $n = 0
        for ($y = 410; $y -lt 460; $y += 2) {
            for ($x = 315; $x -lt 460; $x += 2) {
                $c = $bmp.GetPixel($x, $y)
                if ([Math]::Abs($c.R - 18) -lt 50 -and [Math]::Abs($c.G - 108) -lt 50 -and
                    [Math]::Abs($c.B - 170) -lt 50) { $n++ }
            }
        }
        $bmp.Dispose()
        return $n
    }

    function Click([int]$x, [int]$y) {
        [void][ClickWin]::SetCursorPos($x, $y)
        Start-Sleep -Milliseconds 100
        [ClickWin]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
        Start-Sleep -Milliseconds 80
        [ClickWin]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
        Start-Sleep -Milliseconds 300
    }

    $firstRun = Test-FirstRun
    Say ("FIRST_RUN_PIXELS=" + $firstRun)
    if ($firstRun -gt 200) {
        # First run: the display-name field is autofocused; the click both
        # activates the window and places the caret, then the name is typed.
        Click 544 375
        [System.Windows.Forms.SendKeys]::SendWait($DisplayName)
        Start-Sleep -Milliseconds 300
        Click 400 442
        Say 'CLICKED_CREATE'
        $deadline = (Get-Date).AddSeconds(15)
        while ((Get-Date) -lt $deadline) {
            $firstRun = Test-FirstRun
            if ($firstRun -le 200) { break }
            Start-Sleep -Milliseconds 400
        }
        if ($firstRun -gt 200) {
            # Late re-read: tells a slow switch (the pixels drop after the wait)
            # from a view that never switched at all.
            Start-Sleep -Seconds 10
            $lateRun = Test-FirstRun
            Say ("FIRST_RUN_PIXELS_LATE=" + $lateRun)
            Say 'FAIL create identity did not switch the view'
            exit 1
        }
    } else {
        Say 'ALREADY_INITIALIZED'
    }

    # Main view, bottom strip, right end: the "Show QR code" button (its
    # label centre is screen (677,695) for this build).
    Click 677 695
    Say 'CLICKED_SHARE'
    exit 0
} catch {
    Say ('FAIL ' + $_.Exception.Message)
    exit 1
}