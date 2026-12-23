# win-uia-action.ps1 - the host-gate's console-session UIA driver for the
# rhYdesk Windows VM (task rd47b). The QR-route script (win-click-share.ps1)
# only knows the first-run and share buttons; the host gate needs the rest of
# the console's UI driven by script: answering the pairing claim and the
# daemon's consent prompt, stopping a live session from the host strip,
# proving the injected mouse moved the real cursor, reading Notepad back and
# timing the Stop-sharing teardown. Like every GUI step it runs as a scheduled
# task: a process started over SSH lands in the sshd session (session 0) and
# sees none of the console desktop.
#
# Usage: win-uia-action.ps1 -Action <mode> -Log <path> [options]
#
#   -Action click -Button <name> [-ProcessName <name>] [-TimeoutSec <n>]
#       Wait for a button with that exact UIA name inside the named
#       process's window (default rhydesk - the Flutter app carries the
#       claim and consent prompts) and invoke it. The polling loop is also
#       what switches Flutter's semantics tree on for the first time.
#
#   -Action click-stop -Log <path> -WatchLog <path> [-TimeoutSec <n>]
#       Click the host strip's "Stop sharing" and time the teardown: poll
#       the daemon's own log (the gate redirects rhydeskd's stdout to it)
#       for the next "session with" line and report the milliseconds from
#       the click to the line. One clock, one machine: no SSH latency in
#       the measurement.
#
#   -Action cursor [-Seconds <n>]
#       Log the real cursor position every 100 ms for a few seconds, so the
#       gate can see the remote session's mouse land.
#
#   -Action read-notepad
#       Log the text of the Notepad window (UIA value), so typed text that
#       arrived through the session can be read back over SSH.
#
#   -Action focus-notepad
#       Bring Notepad to the foreground so injected keys land in it.
#
#   -Action read-strip [-TimeoutSec <n>]
#       Poll the app window for the host strip's "Being viewed by ..." text (the
#       connected indicator the tray backend mirrors) and log it, so the gate can
#       prove the connection was announced while a session is live.
param(
    [Parameter(Mandatory = $true)][string]$Action,
    [Parameter(Mandatory = $true)][string]$Log,
    [string]$Button = '',
    [string]$ProcessName = 'rhydesk',
    [string]$WatchLog = '',
    [int]$TimeoutSec = 45,
    [double]$Seconds = 3
)

$ErrorActionPreference = 'Stop'
function Say([string]$message) {
    Add-Content -Path $Log -Value ("{0} {1}" -f (Get-Date -Format 'HH:mm:ss.fff'), $message)
}

try {
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    Add-Type -AssemblyName System.Windows.Forms
    Add-Type -TypeDefinition @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class UiWin {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc proc, IntPtr l);
    [DllImport("user32.dll")] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
}
"@

    # The Flutter window keeps MainWindowHandle at 0 (the QR-route script proves
    # it, which is why it enumerates), so a process's window is found by
    # enumeration: the app's FLUTTER_RUNNER_WIN32_WINDOW first, then the
    # process's dialog windows (#32770 - the daemon's consent dialog is a
    # MessageBoxW owned by rhydeskd), then any other visible window of it.
    function Find-Hwnd([string]$procName) {
        $deadline = (Get-Date).AddSeconds(30)
        while ((Get-Date) -lt $deadline) {
            $pids = @(Get-Process $procName -ErrorAction SilentlyContinue | ForEach-Object { [uint32]$_.Id })
            if ($pids.Count -gt 0) {
                $script:uFlutter = [IntPtr]::Zero
                $script:uDialog = [IntPtr]::Zero
                $script:uOther = [IntPtr]::Zero
                $cb = [UiWin+EnumProc]{
                    param($h, $l)
                    $procId = [uint32]0
                    [void][UiWin]::GetWindowThreadProcessId($h, [ref]$procId)
                    if ($pids -notcontains $procId) { return $true }
                    if (-not [UiWin]::IsWindowVisible($h)) { return $true }
                    $cls = New-Object System.Text.StringBuilder 256
                    [void][UiWin]::GetClassName($h, $cls, 256)
                    $c = $cls.ToString()
                    if ($c -eq 'FLUTTER_RUNNER_WIN32_WINDOW' -and $script:uFlutter -eq [IntPtr]::Zero) { $script:uFlutter = $h }
                    elseif ($c -eq '#32770' -and $script:uDialog -eq [IntPtr]::Zero) { $script:uDialog = $h }
                    elseif ($script:uOther -eq [IntPtr]::Zero) { $script:uOther = $h }
                    return $true
                }
                [void][UiWin]::EnumWindows($cb, [IntPtr]::Zero)
                if ($script:uFlutter -ne [IntPtr]::Zero) { return $script:uFlutter }
                if ($script:uDialog -ne [IntPtr]::Zero) { return $script:uDialog }
                if ($script:uOther -ne [IntPtr]::Zero) { return $script:uOther }
            }
            Start-Sleep -Milliseconds 250
        }
        return [IntPtr]::Zero
    }

    switch ($Action) {
        'click' {
            # The gate underscores spaced button names to survive the schtasks
            # command line; restore them so the UIA search and the marker carry
            # the real button text ("Allow control", "View only").
            $Button = $Button -replace '_', ' '
            $hwnd = Find-Hwnd $ProcessName
            if ($hwnd -eq [IntPtr]::Zero) { Say "FAIL no window for $ProcessName"; exit 1 }
            $root = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
            $condition = New-Object System.Windows.Automation.PropertyCondition(
                [System.Windows.Automation.AutomationElement]::NameProperty, $Button)
            $found = $null
            $deadline = (Get-Date).AddSeconds($TimeoutSec)
            while ((Get-Date) -lt $deadline) {
                $found = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
                if ($found) { break }
                Start-Sleep -Milliseconds 250
            }
            if (-not $found) { Say "FAIL button '$Button' never appeared"; exit 1 }
            $invoke = $null
            if (-not $found.TryGetCurrentPattern(
                    [System.Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
                Say "FAIL '$Button' is not invokable"
                exit 1
            }
            $invoke.Invoke()
            Say "CLICKED $Button"
        }
        'click-stop' {
            # The strip's Stop sharing, timed against the daemon's own log:
            # the click lands, the daemon tears the session down and writes
            # the "session with ... ended" line; both timestamps come off
            # this one clock, so the gap is the real teardown time.
            $hwnd = Find-Hwnd 'rhydesk'
            if ($hwnd -eq [IntPtr]::Zero) { Say 'FAIL no rhydesk window'; exit 1 }
            $root = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
            $condition = New-Object System.Windows.Automation.PropertyCondition(
                [System.Windows.Automation.AutomationElement]::NameProperty, 'Stop sharing')
            $stop = $null
            $deadline = (Get-Date).AddSeconds($TimeoutSec)
            while ((Get-Date) -lt $deadline) {
                $stop = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
                if ($stop) { break }
                Start-Sleep -Milliseconds 100
            }
            if (-not $stop) { Say 'FAIL no Stop sharing button (no live session?)'; exit 1 }
            $invoke = $null
            if (-not $stop.TryGetCurrentPattern(
                    [System.Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
                Say 'FAIL Stop sharing is not invokable'
                exit 1
            }
            # The log grows from wherever it stood at the click; anything
            # written after that is this session's ending.
            $startLen = 0
            if (Test-Path $WatchLog) { $startLen = (Get-Item $WatchLog).Length }
            $t0 = Get-Date
            $invoke.Invoke()
            Say 'CLICKED Stop sharing'
            $deadline = $t0.AddSeconds($TimeoutSec)
            while ((Get-Date) -lt $deadline) {
                if (Test-Path $WatchLog) {
                    $text = ''
                    try {
                        $fs = [System.IO.File]::Open($WatchLog, 'Open', 'Read', 'ReadWrite')
                        try {
                            $fs.Seek($startLen, [System.IO.SeekOrigin]::Begin) | Out-Null
                            $reader = New-Object System.IO.StreamReader($fs)
                            $text = $reader.ReadToEnd()
                        } finally { $fs.Dispose() }
                    } catch { $text = '' }
                    if ($text -match 'session with .* (ended|failed)') {
                        $ms = [math]::Round(((Get-Date) - $t0).TotalMilliseconds)
                        Say "STOP_SHARING_MS=$ms"
                        Say "LOG_LINE=$($Matches[0])"
                        exit 0
                    }
                }
                Start-Sleep -Milliseconds 5
            }
            Say 'FAIL the session never ended after Stop sharing'
            exit 1
        }
        'cursor' {
            $deadline = (Get-Date).AddSeconds($Seconds)
            while ((Get-Date) -lt $deadline) {
                $pos = [System.Windows.Forms.Cursor]::Position
                Say ("CURSOR {0},{1}" -f $pos.X, $pos.Y)
                Start-Sleep -Milliseconds 100
            }
        }
        'read-notepad' {
            $hwnd = Find-Hwnd 'notepad'
            if ($hwnd -eq [IntPtr]::Zero) { Say 'FAIL no Notepad window'; exit 1 }
            $root = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
            $docCondition = New-Object System.Windows.Automation.PropertyCondition(
                [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
                [System.Windows.Automation.ControlType]::Document)
            $doc = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $docCondition)
            $value = $null
            if ($doc -and $doc.TryGetCurrentPattern(
                    [System.Windows.Automation.ValuePattern]::Pattern, [ref]$value)) {
                $value = $value.Current.Value
            } elseif ($doc) {
                $textPattern = $null
                if ($doc.TryGetCurrentPattern(
                        [System.Windows.Automation.TextPattern]::Pattern, [ref]$textPattern)) {
                    $docRange = $textPattern.DocumentRange
                    $value = $docRange.GetText(-1)
                }
            }
            if ($null -eq $value) { Say 'FAIL Notepad text unreadable'; exit 1 }
            Say ("NOTEPAD_TEXT=" + ($value -replace "`r`n", '\n' -replace "`n", '\n'))
        }
        'focus-notepad' {
            $hwnd = Find-Hwnd 'notepad'
            if ($hwnd -eq [IntPtr]::Zero) { Say 'FAIL no Notepad window'; exit 1 }
            Add-Type -Namespace Win32 -Name Foreground -MemberDefinition @'
                [DllImport("user32.dll")]
                public static extern bool SetForegroundWindow(IntPtr handle);
'@
            [Win32.Foreground]::SetForegroundWindow($hwnd) | Out-Null
            Start-Sleep -Milliseconds 300
            Say 'FOCUSED notepad'
        }
        'read-strip' {
            # The host strip's connected indicator: "Being viewed by <name>
            # (<scope>)". Poll until it appears (a session must be live), then
            # log it so the gate can prove the announcement.
            $hwnd = Find-Hwnd 'rhydesk'
            if ($hwnd -eq [IntPtr]::Zero) { Say 'FAIL no rhydesk window'; exit 1 }
            $root = [System.Windows.Automation.AutomationElement]::FromHandle($hwnd)
            $textCond = New-Object System.Windows.Automation.PropertyCondition(
                [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
                [System.Windows.Automation.ControlType]::Text)
            $deadline = (Get-Date).AddSeconds($TimeoutSec)
            $strip = ''
            while ((Get-Date) -lt $deadline) {
                $all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, $textCond)
                foreach ($el in $all) {
                    if ($el.Current.Name -match 'Being viewed by') { $strip = $el.Current.Name; break }
                }
                if ($strip) { break }
                Start-Sleep -Milliseconds 250
            }
            if (-not $strip) { Say 'FAIL no host strip (no live session?)'; exit 1 }
            Say ("STRIP=" + $strip)
        }
        default {
            Say "FAIL unknown action $Action"
            exit 2
        }
    }
    exit 0
} catch {
    Say ("FAIL " + $_.Exception.Message)
    exit 1
}